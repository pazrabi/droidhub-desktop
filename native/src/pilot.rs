//! Offline endurance reports. Event streams contain no device or run identifiers.
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, BufRead, BufReader, Write},
    path::Path,
};
const STATUSES: [&str; 4] = ["succeeded", "failed", "partial", "cancelled"];
const END_FIELDS: [&str; 3] = ["crashes", "lost_runs", "remaining_children"];
const SCENARIO: &str = "usb_diagnostics";

#[derive(Default)]
struct Log {
    synthetic: bool,
    lines: u64,
    start: Option<f64>,
    last: f64,
    starts: u64,
    stops: u64,
    first_start: Option<u64>,
    last_stop: Option<u64>,
    shutdown: Option<[u64; 3]>,
    runs: [u64; 4],
    fingerprints: BTreeMap<String, usize>,
    waiting_for_return: bool,
    disconnected: u64,
    reconnected: u64,
    cycles: u64,
    samples: u64,
    baseline: Option<(f64, f64)>,
    peak: f64,
    last_sample: f64,
}
pub(crate) fn fingerprint(id: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(id.as_bytes()))
}
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn positive(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite() && *x >= 0.)
}
fn status_index(s: &str) -> Option<usize> {
    STATUSES.iter().position(|v| *v == s)
}
impl Log {
    fn add(&mut self, v: &Value, warmup: f64, audit: bool) -> Option<()> {
        let t = positive(&v["elapsed_sec"])?;
        if t < self.last || (!audit && self.stops > 0) || (audit && v.get("run_id").is_some()) {
            return None;
        }
        if let Some(flag) = v.get("synthetic") {
            self.synthetic |= flag.as_bool()?;
        }
        self.last = t;
        match v["type"].as_str()? {
            "start" => {
                if !audit && self.lines > 0 {
                    return None;
                }
                self.starts += 1;
                self.start.get_or_insert(t);
                self.first_start.get_or_insert(self.lines);
            }
            "shutdown" => {
                self.stops += 1;
                self.last_stop = Some(self.lines);
                let mut counters = [0; 3];
                for (counter, key) in counters.iter_mut().zip(END_FIELDS) {
                    *counter = v[key].as_u64()?;
                }
                self.shutdown = Some(counters);
            }
            "sample" => {
                let rss = positive(&v["rss_mb"]).filter(|n| *n > 0.)?;
                if t >= self.start.unwrap_or_default() + warmup {
                    self.samples += 1;
                    self.baseline.get_or_insert((t, rss));
                    self.peak = self.peak.max(rss);
                    self.last_sample = t;
                }
            }
            "run" => {
                let i = status_index(v["status"].as_str()?)?;
                if let Some(key) = v.get("run_sha256") {
                    let hash = key.as_str()?;
                    if hash.len() != 64
                        || !hash
                            .bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                        || self.fingerprints.insert(hash.to_owned(), i).is_some()
                    {
                        return None;
                    }
                }
                self.runs[i] += 1;
            }
            "disconnect" => {
                self.disconnected += 1;
                self.waiting_for_return = true;
            }
            "reconnect" => {
                self.reconnected += 1;
                if std::mem::take(&mut self.waiting_for_return) {
                    self.cycles += 1;
                }
            }
            _ => return None,
        }
        self.lines += 1;
        Some(())
    }
    fn read(path: &Path, warmup: f64, audit: bool) -> io::Result<Self> {
        if !warmup.is_finite() || warmup < 0. || !path.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut log = Self::default();
        for (i, line) in BufReader::new(File::open(path)?).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            serde_json::from_str::<Value>(&line)
                .ok()
                .and_then(|v| log.add(&v, warmup, audit))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Некорректное событие в строке {}", i + 1),
                    )
                })?;
        }
        if (audit && log.lines == 0)
            || (!log.fingerprints.is_empty()
                && log.fingerprints.len() as u64 != log.runs.iter().sum::<u64>())
        {
            return Err(invalid());
        }
        Ok(log)
    }
}
pub fn report(path: &Path, warmup: f64) -> io::Result<Value> {
    let l = Log::read(path, warmup, false)?;
    let duration = l.last - l.start.unwrap_or_default();
    let hours = duration / 3600.;
    let total: u64 = l.runs.iter().sum();
    let [success, failed, partial, cancelled] = l.runs;
    let rate = success as f64 / total.max(1) as f64 * 100.;
    let first = l
        .baseline
        .filter(|(t, _)| l.last_sample > *t)
        .map(|(_, rss)| rss);
    let growth = first.map(|base| (l.peak - base) / base * 100.);
    if growth.is_some_and(|x| !x.is_finite()) {
        return Err(invalid());
    }
    let rss_ok = growth.map(|p| p <= 20.);
    let [crashes, lost, children] = [0, 1, 2].map(|i| l.shutdown.map(|values| values[i]));
    let [c_ok, l_ok, k_ok] = [crashes, lost, children].map(|v| v.map(|n| n == 0));
    let mut reasons = vec![];
    for (v, label) in [
        (crashes, "Число падений (crashes)"),
        (lost, "Число потерянных запусков (lost_runs)"),
        (
            children,
            "Число оставшихся дочерних процессов (remaining_children)",
        ),
    ] {
        if let Some(n) = v.filter(|n| *n > 0) {
            reasons.push(format!("{label}: {n} > 0"));
        }
    }
    if let Some(p) = growth.filter(|p| *p > 20.) {
        reasons.push(format!("Рост RSS превысил порог: {p:.2}% > 20.0%"));
    }
    let defects = !reasons.is_empty();
    let start = l.start.is_some();
    let end = l.shutdown.is_some();
    if !start {
        reasons.push("Отсутствует запись 'start'".into())
    }
    if !end {
        reasons.push("Отсутствует запись 'shutdown'".into())
    }
    if first.is_none() {
        reasons.push(format!(
            "Нужны измерения RSS в два разных момента после прогрева ({warmup:.1} с)"
        ));
    }
    if duration < 28800. {
        reasons.push(format!(
            "Длительность недостаточна: {duration:.1} с ({hours:.2} ч) < 28800.0 с (8.0 ч)"
        ));
    }
    if total < 100 {
        reasons.push(format!(
            "Число завершённых запусков недостаточно: {total} < 100"
        ));
    }
    if l.cycles < 20 {
        reasons.push(format!(
            "Число полных циклов disconnect/reconnect недостаточно: {} < 20",
            l.cycles
        ));
    }
    let status = if defects {
        "fail"
    } else if reasons.is_empty() {
        "pass"
    } else {
        "incomplete"
    };
    let rss = json!({"warmup_sec":warmup,"post_warmup_samples_count":l.samples,"first_rss_mb":first,"max_rss_mb":first.map(|_|l.peak),"growth_pct":growth,"threshold_pct":20.0,"threshold_passed":rss_ok,"formula":"((max_rss_mb - first_rss_mb) / first_rss_mb) * 100"});
    let shutdown = json!({"crashes":crashes,"lost_runs":lost,"remaining_children":children,"zero_crashes_passed":c_ok,"zero_lost_runs_passed":l_ok,"zero_remaining_children_passed":k_ok});
    let thresholds = json!({"duration_passed":duration>=28800.,"runs_passed":total>=100,"cycles_passed":l.cycles>=20,"rss_passed":rss_ok==Some(true),"crashes_passed":c_ok==Some(true),"lost_runs_passed":l_ok==Some(true),"remaining_children_passed":k_ok==Some(true),"all_thresholds_passed":reasons.is_empty()});
    Ok(
        json!({"status":status,"synthetic":l.synthetic,"reasons":reasons,"rss":rss,"shutdown":shutdown,"thresholds_summary":thresholds,
            "input_completeness":{"records_count":l.lines,"has_start":start,"has_shutdown":end,"is_shutdown_final":end,"is_complete":start&&end},
            "duration":{"duration_sec":duration,"duration_hours":hours,"threshold_sec":28800.0,"threshold_passed":duration>=28800.},
            "runs":{"total_runs":total,"succeeded_runs":success,"partial_runs":partial,"failed_runs":failed,"cancelled_runs":cancelled,"success_rate_pct":rate,"threshold_runs":100,"threshold_passed":total>=100},
            "cycles":{"full_cycles":l.cycles,"disconnect_count":l.disconnected,"reconnect_count":l.reconnected,"unpaired_disconnects":l.disconnected-l.cycles,"unpaired_reconnects":l.reconnected-l.cycles,"threshold_cycles":20,"threshold_passed":l.cycles>=20},
            "example_invocation":"droidhub-core --soak-report soak.jsonl --warmup-sec 600",
            "minimal_jsonl_format":example()
        }),
    )
}
fn example() -> Value {
    json!([{"elapsed_sec":0.0,"type":"start"},{"elapsed_sec":600.0,"type":"sample","rss_mb":150.0},{"elapsed_sec":650.0,"type":"run","status":"succeeded"},{"elapsed_sec":700.0,"type":"disconnect"},{"elapsed_sec":720.0,"type":"reconnect"},{"elapsed_sec":28800.0,"type":"shutdown","crashes":0,"lost_runs":0,"remaining_children":0}])
}
fn counts([s, f, p, c]: [u64; 4]) -> Value {
    json!({"succeeded":s,"failed":f,"partial":p,"cancelled":c,"total":s+f+p+c})
}
pub fn audit(events: &Path, snapshot: &Path) -> io::Result<Value> {
    let l = Log::read(events, 0., true)?;
    let db = crate::compare::closed_db(snapshot).map_err(|_| invalid())?;
    let mut stmt = db
        .prepare("SELECT run_id,scenario,status FROM runs")
        .map_err(|_| invalid())?;
    let mut rows = stmt.query([]).map_err(|_| invalid())?;
    let mut ids = BTreeSet::new();
    let exact = !l.fingerprints.is_empty();
    let mut unmatched = l.fingerprints;
    let mut totals = [0; 4];
    let (mut foreign, mut pending, mut unknown) = (false, false, false);
    while let Some(row) = rows.next().map_err(|_| invalid())? {
        let id: String = row.get(0).map_err(|_| invalid())?;
        if id.trim().is_empty() || !ids.insert(id.clone()) {
            return Err(invalid());
        }
        let ours = row.get::<_, String>(1).is_ok_and(|s| s == SCENARIO);
        foreign |= !ours;
        let s = row.get::<_, String>(2).unwrap_or_default();
        if matches!(s.as_str(), "queued" | "running") {
            pending = true
        } else if let Some(i) = status_index(&s) {
            if ours {
                totals[i] += 1;
                if exact {
                    let key = fingerprint(&id);
                    if unmatched.get(&key) == Some(&i) {
                        unmatched.remove(&key);
                    }
                }
            }
        } else {
            unknown = true
        }
    }
    let mut issues = vec![];
    let mut flag = |condition: bool, msg: &str| {
        if condition {
            issues.push(msg.to_owned())
        }
    };
    flag(l.starts > 1, "Multiple start events");
    flag(l.stops > 1, "Multiple shutdown events");
    flag(
        l.first_start.is_some_and(|n| n != 0),
        "Events recorded before start event",
    );
    flag(l.starts == 0, "Missing start event");
    flag(l.stops == 0, "Missing shutdown event");
    if let (Some(a), Some(b)) = (l.first_start, l.last_stop) {
        flag(a > b, "Shutdown event occurred before start event");
        flag(b + 1 != l.lines, "Events recorded after shutdown event");
    }
    let complete = issues.is_empty();
    if !unmatched.is_empty() {
        issues.push("Запуски или их статусы не совпадают с журналом".into());
    }
    for (condition, msg) in [
        (
            foreign,
            "Snapshot contains scenarios other than usb_diagnostics",
        ),
        (
            pending,
            "Snapshot contains pending runs (queued or running)",
        ),
        (
            unknown,
            "Snapshot contains runs with unrecognized or non-terminal status",
        ),
    ] {
        if condition {
            issues.push(msg.into());
        }
    }
    for ((st, n), m) in STATUSES.into_iter().zip(l.runs).zip(totals) {
        if n != m {
            issues.push(format!(
                "Count mismatch for '{st}': events={n}, snapshot={m}"
            ))
        }
    }
    let status = if issues.is_empty() {
        "match"
    } else if !complete || pending {
        "incomplete"
    } else {
        "mismatch"
    };
    Ok(
        json!({"status":status,"match":issues.is_empty(),"scenario":SCENARIO,
        "lifecycle":{"has_start":l.starts>0,"has_shutdown":l.stops>0,"complete":complete},
        "counts":{"events":counts(l.runs),"snapshot":counts(totals)},"differences":issues,
        "comparison":if exact {"run_sha256"}else{"counts"},
        "limitation":if exact {"Сопоставлены отпечатки запусков и статусы. Данные отдельных шагов не проверялись."}else{"Проверены только количества по статусам. Идентификаторы запусков не сверялись."}}),
    )
}

pub fn rehearse(out: &Path, n: usize) -> io::Result<Value> {
    if !matches!(n, 1 | 2 | 20) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    crate::storage::new_dir(out, || {
        let events = out.join("synthetic_pilot.jsonl");
        let snapshot = out.join("synthetic_runs.sqlite3");
        let mut file = io::BufWriter::new(File::create_new(&events)?);
        let mut emit = |t: u64, kind: &str, mut v: Value| -> io::Result<()> {
            v["type"] = kind.into();
            v["elapsed_sec"] = (t as f64).into();
            v["synthetic"] = true.into();
            writeln!(file, "{v}")
        };
        let devices: Vec<_> = (1..=n)
            .map(|i| format!("SYNTHETIC-DEVICE-{i:02}"))
            .collect();
        let bindings: serde_json::Map<_, _> = devices
            .iter()
            .enumerate()
            .map(|(i, d)| (d.clone(), Value::String((i + 1).to_string())))
            .collect();
        let request = json!({"scenario":SCENARIO,"params":{"check_frame":false,"route":"usb"},"bindings":bindings});
        let journal = crate::journal::Journal::open(&snapshot).map_err(io::Error::other)?;
        emit(0, "start", json!({}))?;
        // Same monotonic-clock origin and floating-point schedule as the legacy rehearsal.
        let origin = 1000.;
        let mut next = origin;
        let mut samples = 0;
        let mut runs = 0;
        let mut offline = false;
        for t in (0..=28800u64).step_by(10) {
            if t % 60 == 0 {
                samples += 1;
                let rss = 150. + 6. * (t as f64 / 28800.);
                emit(
                    t,
                    "sample",
                    json!({"rss_mb":format!("{rss:.2}").parse::<f64>().unwrap()}),
                )?;
            }
            let disconnected = (600..26400).contains(&t) && (t - 600) % 1200 < 60;
            if offline != disconnected {
                offline = disconnected;
                emit(
                    t,
                    if offline { "disconnect" } else { "reconnect" },
                    json!({}),
                )?;
            }
            if runs < 110 && t as f64 + origin >= next {
                runs += 1;
                next += 28800. / 110.;
                let id = format!("synthetic-{runs:04}");
                journal.begin(&id, &request).map_err(io::Error::other)?;
                for (i, d) in devices.iter().enumerate() {
                    let result = if offline && i == 0 {
                        json!({"status":"failed","device_id":d,"code":"USB_DISCONNECTED","route":"usb"})
                    } else {
                        json!({"status":"succeeded","device_id":d,"step":"ready","route":"usb"})
                    };
                    journal.record(&id, d, &result).map_err(io::Error::other)?;
                }
                let status = journal.finish(&id).map_err(io::Error::other)?;
                emit(t, "run", json!({"status":status}))?;
            }
        }
        emit(
            28800,
            "shutdown",
            json!({"crashes":0,"lost_runs":0,"remaining_children":0}),
        )?;
        file.flush()?;
        drop(file);
        drop(journal);
        let soak = report(&events, 600.)?;
        let check = audit(&events, &snapshot)?;
        let passed = soak["synthetic"] == true && soak["status"] == "pass";
        let result = json!({"synthetic":true,"hardware_evidence":false,"measured_scope":"logic_only",
            "notice":"SYNTHETIC · synthetic=true · Имитация без физических устройств. Время и память заданы синтетически.",
            "recorder_summary":{"duration_sec":28800.0,"runs_recorded":runs,"samples_recorded":samples,"crashes":0,"lost_runs":0,"remaining_children":0,"interrupted":false,"has_shutdown":true},
            "artifacts":{"output_dir":".","jsonl":"synthetic_pilot.jsonl","sqlite":"synthetic_runs.sqlite3","soak_report":"synthetic_soak_report.json","rehearsal_report":"synthetic_rehearsal_report.json"},
            "devices_count":n,"synthetic_devices":devices,"tracked_synthetic_device":devices[0],
            "virtual_clock":{"virtual_duration_sec":28800.0,"virtual_duration_hours":8.0,"timestamps_are_synthetic":true},
            "status":if passed&&check["match"]==true{"pass"}else{"fail"},
            "reconciliation":{"simulated_thresholds_passed":passed,"sqlite_audit_matched":check["match"],"runs_in_jsonl":check["counts"]["events"]["total"],"runs_in_sqlite":check["counts"]["snapshot"]["total"]},
            "soak_report":soak,"sqlite_audit":check});
        for (name, value) in [
            ("synthetic_soak_report.json", &soak),
            ("synthetic_rehearsal_report.json", &result),
        ] {
            let file = File::create_new(out.join(name))?;
            serde_json::to_writer_pretty(file, value)?;
        }
        Ok(result)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn multi_device_simulation_preserves_targets_and_offline_scope() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("simulation");
        assert!(rehearse(&out, 3).is_err());
        assert!(!out.exists());
        let v = rehearse(&out, 20).unwrap();
        assert_eq!(v["recorder_summary"]["samples_recorded"], 481);
        assert_eq!(v["soak_report"]["cycles"]["full_cycles"], 22);
        let db = crate::compare::closed_db(&out.join("synthetic_runs.sqlite3")).unwrap();
        let counts=db.query_row("SELECT COUNT(*),SUM(status='failed'),SUM(status='failed' AND device_id!='SYNTHETIC-DEVICE-01') FROM run_targets",[],|r|Ok((r.get::<_,usize>(0)?,r.get::<_,usize>(1)?,r.get::<_,usize>(2)?))).unwrap();
        assert_eq!(counts, (2200, 4, 0));
    }
    #[test]
    fn invalid_inputs_do_not_echo_records() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("log");
        let start = json!({"type":"start","elapsed_sec":1});
        for bad in [
            start.clone(),
            json!({"type":"sample","elapsed_sec":0,"rss_mb":10}),
            json!({"type":"sample","elapsed_sec":1,"rss_mb":0}),
            json!({"type":"shutdown","elapsed_sec":4,"crashes":false,"lost_runs":0,"remaining_children":0}),
            json!({"type":"run","status":"private","elapsed_sec":2}),
            json!({"type":"disconnect","elapsed_sec":2,"synthetic":1}),
        ] {
            fs::write(&p, format!("{start}\n{bad}")).unwrap();
            let error = report(&p, 0.).unwrap_err().to_string();
            assert!(error.ends_with('2') && !error.contains("private"));
        }
        assert!(report(&p, f64::NAN).is_err());
    }
    #[test]
    fn warmup_and_defect_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("events");
        fs::write(
            &p,
            r#"{"type":"start","elapsed_sec":50}
{"type":"sample","elapsed_sec":600,"rss_mb":999}
{"type":"sample","elapsed_sec":650,"rss_mb":100}
{"type":"sample","elapsed_sec":650,"rss_mb":120}
{"type":"reconnect","elapsed_sec":651}
{"type":"disconnect","elapsed_sec":652}
"#,
        )
        .unwrap();
        let v = report(&p, 600.).unwrap();
        assert!(v["rss"]["growth_pct"].is_null());
        assert_eq!(v["cycles"]["full_cycles"], 0);
        assert_eq!(v["status"], "incomplete");
        let mut f = File::options().append(true).open(&p).unwrap();
        writeln!(
            f,
            "{}",
            json!({"type":"sample","elapsed_sec":700,"rss_mb":105})
        )
        .unwrap();
        let v = report(&p, 600.).unwrap();
        assert_eq!(v["rss"]["growth_pct"], 20.);
        assert_eq!(v["rss"]["threshold_passed"], true);
        writeln!(f,"{}",json!({"type":"shutdown","elapsed_sec":800,"crashes":1,"lost_runs":2,"remaining_children":0})).unwrap();
        assert_eq!(report(&p, 600.).unwrap()["status"], "fail");
        writeln!(f, "{}", json!({"type":"disconnect","elapsed_sec":801})).unwrap();
        assert!(report(&p, 600.).is_err());
    }
    #[test]
    fn same_totals_cannot_hide_swapped_runs() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("log");
        let db = d.path().join("db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE runs(run_id,scenario,status);INSERT INTO runs VALUES ('a','usb_diagnostics','succeeded'),('b','usb_diagnostics','failed')").unwrap();
        drop(conn);
        let make = |a: &str, b: &str| {
            let rows = [
                json!({"type":"start","elapsed_sec":0}),
                json!({"type":"run","elapsed_sec":1,"status":"succeeded","run_sha256":fingerprint(a)}),
                json!({"type":"run","elapsed_sec":2,"status":"failed","run_sha256":fingerprint(b)}),
                json!({"type":"shutdown","elapsed_sec":3,"crashes":0,"lost_runs":0,"remaining_children":0}),
            ];
            fs::write(&log, rows.map(|v| v.to_string()).join("\n")).unwrap();
            audit(&log, &db)
        };
        assert_eq!(make("a", "b").unwrap()["status"], "match");
        assert_eq!(make("b", "a").unwrap()["status"], "mismatch");
        assert!(make("a", "a").is_err());
    }
    #[test]
    fn audit_blocks_pending_unknown_and_changed_counts() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("events");
        let db = d.path().join("snapshot");
        let mut lines = String::new();
        for row in example().as_array().unwrap() {
            lines.push_str(&format!("{row}\n"));
        }
        fs::write(&p, &lines).unwrap();
        let edit = |sql| {
            rusqlite::Connection::open(&db)
                .unwrap()
                .execute_batch(sql)
                .unwrap()
        };
        edit("CREATE TABLE runs(run_id,scenario,status);INSERT INTO runs VALUES('private','usb_diagnostics','succeeded')");
        assert_eq!(audit(&p, &db).unwrap()["status"], "match");
        edit("UPDATE runs SET status='failed'");
        let v = audit(&p, &db).unwrap();
        assert_eq!(v["status"], "mismatch");
        assert!(!v.to_string().contains("private"));
        edit("UPDATE runs SET status='running'");
        assert_eq!(audit(&p, &db).unwrap()["status"], "incomplete");
        edit("UPDATE runs SET status='other'");
        assert_eq!(audit(&p, &db).unwrap()["status"], "mismatch");
        fs::write(
            &p,
            lines.replace(
                "\"type\":\"run\"",
                "\"type\":\"run\",\"run_id\":\"private\"",
            ),
        )
        .unwrap();
        assert!(audit(&p, &db).is_err());
        fs::write(&p, &lines).unwrap();
        fs::write(d.path().join("snapshot-wal"), "pending").unwrap();
        assert!(audit(&p, &db).is_err());
    }
}
