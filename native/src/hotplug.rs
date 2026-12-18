//! Operator-timed observations, independent of ADB and device identifiers.
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::Path,
    time::Instant,
};
const EDGES: [&str; 2] = ["disconnect", "reconnect"];
const KINDS: [&str; 3] = ["marker", "adb", "park"];
fn index(names: &[&str], name: &str) -> Option<usize> {
    names.iter().position(|v| *v == name)
}

pub struct Recorder {
    file: File,
    start: Instant,
    seen: BTreeSet<(u64, usize, usize)>,
}
impl Recorder {
    pub fn create(path: &Path) -> io::Result<Self> {
        let mut opt = File::options();
        opt.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opt.mode(0o600);
        }
        Ok(Self {
            file: opt.open(path)?,
            start: Instant::now(),
            seen: BTreeSet::new(),
        })
    }
    pub fn mark(&mut self, cycle: u64, edge: &str, kind: &str) -> io::Result<()> {
        let t = self.start.elapsed().as_secs_f64();
        let (Some(e), Some(k), true) = (index(&EDGES, edge), index(&KINDS, kind), cycle > 0) else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        if !self.seen.insert((cycle, e, k)) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        writeln!(
            self.file,
            "{}",
            json!({"cycle":cycle,"edge":edge,"kind":kind,"elapsed_sec":t})
        )?;
        self.file.flush()
    }
}
pub fn record(path: &Path, lines: impl BufRead, mut warnings: impl Write) -> io::Result<()> {
    let mut log = Recorder::create(path)?;
    for line in lines.lines() {
        let line = line?;
        let parts: Vec<_> = line.split_whitespace().collect();
        let result = match parts.as_slice() {
            [] => continue,
            ["quit"] => break,
            [c, e, k] => log.mark(c.parse().unwrap_or(0), e, k),
            _ => Err(io::ErrorKind::InvalidInput.into()),
        };
        if let Err(e) = result {
            match e.kind() {
                io::ErrorKind::AlreadyExists => writeln!(warnings, "Повтор события пропущен")?,
                io::ErrorKind::InvalidInput => {
                    writeln!(warnings, "Формат ввода — 1 disconnect marker")?
                }
                _ => return Err(e),
            }
        }
    }
    Ok(())
}

type Events = [Vec<(usize, f64)>; 3];
#[derive(Default)]
struct Stats {
    times: [Vec<f64>; 3],
    order: [usize; 3],
    issues: [u128; 3],
    notes: Vec<String>,
}
impl Stats {
    fn observe(&mut self, cycle: u64, edge: &str, span: u64, events: &Events) -> Value {
        let mut errors = vec![];
        let mut missing = vec![];
        let mut present = vec![];
        for (name, list) in KINDS.iter().zip(events) {
            if list.is_empty() {
                missing.push(*name)
            } else {
                present.push(*name)
            }
            if list.len() > 1 {
                let lines: Vec<_> = list.iter().map(|r| r.0).collect();
                errors.push(format!(
                    "duplicate {name} ({} occurrences on lines {lines:?})",
                    lines.len()
                ));
            }
        }
        if !errors.is_empty() {
            self.issues[1] += 1;
        }
        if !missing.is_empty() {
            self.issues[0] += u128::from(span);
            errors.push(if present.is_empty() {
                let mut s = "incomplete set: cycle transition missing entirely".to_owned();
                if span > 1 {
                    s.push_str(&format!(" (cycles {cycle}–{})", cycle + (span - 1)))
                }
                s
            } else {
                format!(
                    "incomplete set: missing {} (present: {})",
                    missing.join(", "),
                    present.join(", ")
                )
            });
        }
        if let [(_, marker)] = events[0].as_slice() {
            let before = errors.len();
            for k in 1..=2 {
                for (line, t) in &events[k] {
                    if t < marker {
                        errors.push(format!("observation before marker: {} ({t:.4}s) < marker ({marker:.4}s) [line {line}]",KINDS[k]));
                    }
                }
            }
            if errors.len() != before {
                self.issues[2] += 1;
            }
        }
        self.notes.extend(
            errors
                .iter()
                .map(|msg| format!("Cycle {cycle} {edge}: {msg}")),
        );
        let mut values = [None; 3];
        let mut order = None;
        let mut note = None;
        if errors.is_empty() {
            let [m, a, p] = events.each_ref().map(|v| v[0].1);
            for (i, t) in [a - m, p - m, p - a].into_iter().enumerate() {
                values[i] = Some(t);
                self.times[i].push(t);
            }
            let (i, label, description) = if p < a {
                (
                    1,
                    "park < adb",
                    "park observed before adb (negative adb->park diff, timestamps >= marker)",
                )
            } else if a < p {
                (0, "adb < park", "adb observed before park")
            } else {
                (2, "adb == park", "simultaneous observations")
            };
            self.order[i] += 1;
            order = Some(label);
            note = Some(description);
        }
        json!({"cycle":cycle,"edge":edge,"valid":errors.is_empty(),"marker_to_adb_sec":values[0],"marker_to_park_sec":values[1],"adb_to_park_sec":values[2],"observation_order":order,"order_note":note,"anomalies":errors})
    }
    fn summary(mut self, total: u64) -> Value {
        let n = self.times[1].len();
        let [ma, mp, ap] = self.times.each_mut().map(|times| {
            times.sort_by(f64::total_cmp);
            let percentile = |pct: usize| times.get((pct * n).div_ceil(100).wrapping_sub(1));
            json!({"p50":percentile(50),"p95":percentile(95),"max":times.last()})
        });
        let p95 = &mp["p95"];
        let (status, met, reason) = if n < 30 {
            (
                "INSUFFICIENT_DATA",
                None,
                format!("insufficient data: {n} valid complete observations (< 30 required)"),
            )
        } else {
            let t = p95.as_f64().unwrap();
            let ok = t <= 4.;
            let (s, cmp) = if ok {
                ("PASSED", "<=")
            } else {
                ("FAILED", ">")
            };
            (
                s,
                Some(ok),
                format!("p95 {t:?}s {cmp} 4.0s with {n} valid observations"),
            )
        };
        let [a, p, t] = self.order;
        let [inc, dup, early] = self.issues;
        json!({"status":status,"criterion_met":met,"criterion_reason":reason,"valid_count":n,"total_cycles_seen":total,
    "p95_marker_to_park_sec":p95,"metrics":{"marker_to_adb":ma,"marker_to_park":mp,"adb_to_park":ap},
    "observation_order":{"adb_first":a,"park_first":p,"simultaneous":t},"anomalies_counts":{"incomplete":inc,"duplicates":dup,"before_marker":early},"anomalies":self.notes})
    }
}
fn parse(s: &str) -> Option<(u64, usize, usize, f64)> {
    let v: Value = serde_json::from_str(s).ok()?;
    let c = v["cycle"].as_u64()?;
    let t = v["elapsed_sec"].as_f64()?;
    if v.as_object()?.len() != 4 || c == 0 || !t.is_finite() || t < 0. {
        return None;
    }
    Some((
        c,
        index(&EDGES, v["edge"].as_str()?)?,
        index(&KINDS, v["kind"].as_str()?)?,
        t,
    ))
}
pub fn report(path: &Path) -> io::Result<Value> {
    if !path.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    analyze(BufReader::new(File::open(path)?))
}
fn analyze(input: impl BufRead) -> io::Result<Value> {
    let mut data = BTreeMap::<u64, [Events; 2]>::new();
    let mut present = [false; 2];
    let mut count = 0;
    for line in input.lines() {
        count += 1;
        let (c, e, k, t) = parse(&line?).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Ошибка формата в строке {count}"),
            )
        })?;
        data.entry(c).or_default()[e][k].push((count, t));
        present[e] = true;
    }
    let mut stats = [Stats::default(), Stats::default()];
    let mut cycles = vec![];
    let mut last = 0;
    for (c, pair) in data {
        // Collapse arbitrarily long gaps into one detail per edge.
        if c - last > 1 {
            for i in 0..2 {
                if present[i] {
                    cycles.push(stats[i].observe(
                        last + 1,
                        EDGES[i],
                        c - last - 1,
                        &Events::default(),
                    ));
                }
            }
        }
        for i in 0..2 {
            if present[i] {
                cycles.push(stats[i].observe(c, EDGES[i], 1, &pair[i]));
            }
        }
        last = c;
    }
    let [inc, dup, early] = std::array::from_fn(|i| stats[0].issues[i] + stats[1].issues[i]);
    let [sd, sr] = stats;
    let d = sd.summary(if present[0] { last } else { 0 });
    let r = sr.summary(if present[1] { last } else { 0 });
    let status = if d["status"] == "INSUFFICIENT_DATA" || r["status"] == "INSUFFICIENT_DATA" {
        "INSUFFICIENT_DATA"
    } else if d["status"] == "PASSED" && r["status"] == "PASSED" {
        "PASSED"
    } else {
        "FAILED"
    };
    let incomplete = u64::try_from(inc).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(
        json!({"status":status,"criterion":{"target_metric":"p95 marker->park <= 4.0s","threshold_sec":4.0,"min_observations_per_edge":30,"disconnect_status":d["status"],"reconnect_status":r["status"]},
 "summary":{"total_records_processed":count,"anomalies_total":{"incomplete_sets":incomplete,"duplicates":dup,"observations_before_marker":early}},
 "transitions":{"disconnect":d,"reconnect":r},"cycles":cycles}),
    )
}

pub fn demo_report() -> io::Result<Value> {
    let mut v = analyze(&include_bytes!("../examples/usb-demo.jsonl")[..])?;
    v["demo"] = Value::Bool(true);
    Ok(v)
}

#[test]
fn example_detects_slow_reconnect_only() {
    let v = demo_report().unwrap();
    assert_eq!(v["status"], "FAILED");
    assert_eq!(
        v["transitions"]["disconnect"]["p95_marker_to_park_sec"],
        2.0
    );
    assert_eq!(v["transitions"]["reconnect"]["p95_marker_to_park_sec"], 4.5);
    assert_eq!(v["summary"]["total_records_processed"], 180);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recorder_rejects_malformed_duplicate_and_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("events");
        let mut err = vec![];
        record(&p,&b"bad\n1 disconnect marker\n1 disconnect marker\n1 disconnect park\n1 disconnect adb\nquit\n2 disconnect marker\n"[..],&mut err).unwrap();
        assert_eq!(String::from_utf8(err).unwrap().lines().count(), 2);
        assert!(Recorder::create(&p).is_err());
        let v = report(&p).unwrap();
        assert_eq!(v["summary"]["total_records_processed"], 3);
        assert_eq!(v["transitions"]["disconnect"]["valid_count"], 1);
        assert_eq!(v["status"], "INSUFFICIENT_DATA");
    }
    #[test]
    fn p95_nearest_rank_per_edge() {
        for (n, slow, status) in [
            (29, 0, "INSUFFICIENT_DATA"),
            (30, 1, "PASSED"),
            (30, 2, "FAILED"),
        ] {
            let mut text = String::new();
            for cycle in 1..=n {
                for edge in EDGES {
                    let t = if cycle <= slow && edge == "reconnect" {
                        5
                    } else {
                        4
                    };
                    for (kind, time) in KINDS.into_iter().zip([0, 5, t]) {
                        text.push_str(&format!(
                            "{}\n",
                            json!({"cycle":cycle,"edge":edge,"kind":kind,"elapsed_sec":time})
                        ));
                    }
                }
            }
            let v = analyze(text.as_bytes()).unwrap();
            assert_eq!(v["status"], status);
            assert_eq!(
                v["transitions"]["disconnect"]["metrics"]["adb_to_park"]["p95"],
                -1.
            );
        }
    }
    #[test]
    fn sparse_cycles_duplicates_and_early_observations() {
        let v = analyze(
            &br#"{"cycle":1000000000,"kind":"marker","edge":"reconnect","elapsed_sec":2}
{"cycle":1000000000,"kind":"park","edge":"reconnect","elapsed_sec":1}
{"cycle":1000000000,"kind":"park","edge":"reconnect","elapsed_sec":3}
"#[..],
        )
        .unwrap();
        assert_eq!(v["cycles"].as_array().unwrap().len(), 2);
        assert_eq!(
            v["summary"]["anomalies_total"],
            json!({"incomplete_sets":1000000000,"duplicates":1,"observations_before_marker":1})
        );
    }
    #[test]
    fn invalid_input_fails_without_echo() {
        for text in [
            "\n",
            r#"{"cycle":true,"kind":"marker","edge":"reconnect","elapsed_sec":2}"#,
            r#"{"cycle":1,"kind":"adb","edge":"reconnect","elapsed_sec":-1}"#,
            r#"{"cycle":1,"kind":"adb","edge":"reconnect","elapsed_sec":0,"device":"private"}"#,
        ] {
            assert!(!analyze(text.as_bytes())
                .unwrap_err()
                .to_string()
                .contains("private"));
        }
        let v = analyze(&b""[..]).unwrap();
        assert_eq!(v["status"], "INSUFFICIENT_DATA");
    }
}
