//! Supervise one dedicated Desktop child. No unrelated process is ever stopped.
use crate::{pilot, process_watch::Watch};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Edges(Option<bool>);
impl Edges {
    fn observe(&mut self, connected: Option<bool>) -> Option<&'static str> {
        let old = std::mem::replace(&mut self.0, connected);
        match (old, connected) {
            (Some(true), Some(false)) => Some("disconnect"),
            (Some(false), Some(true)) => Some("reconnect"),
            _ => None,
        }
    }
}

struct Events {
    file: File,
    start: Instant,
    demo: bool,
}
impl Events {
    fn emit(&mut self, kind: &str, mut fields: Value) -> io::Result<()> {
        fields["type"] = kind.into();
        fields["elapsed_sec"] = if kind == "start" {
            0.
        } else {
            self.start.elapsed().as_secs_f64()
        }
        .into();
        if self.demo {
            fields["synthetic"] = true.into();
        }
        writeln!(self.file, "{fields}")?;
        self.file.flush()
    }
}

struct Window(Child);
impl Drop for Window {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub struct Options<'a> {
    pub out: &'a Path,
    pub duration: u64,
    pub runs: u32,
    pub serials: &'a [String],
    pub demo: bool,
    pub expected: Option<&'a BTreeMap<String, String>>,
}

/// Read the GUI selection from a private pipe, preserving duplicate keys
/// until they can be rejected. Do not include parse errors in diagnostics.
pub fn selection(reader: impl io::Read, demo: bool) -> io::Result<BTreeMap<String, String>> {
    use std::io::Read;
    let bad = || io::Error::from(io::ErrorKind::InvalidInput);
    let mut bytes = Vec::new();
    reader.take(32769).read_to_end(&mut bytes)?;
    if bytes.len() > 32768 {
        return Err(bad());
    }
    let pairs: Vec<(String, String)> = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    let count = pairs.len();
    if count > 20 || demo != (count == 0) {
        return Err(bad());
    }
    let map: BTreeMap<_, _> = pairs.into_iter().collect();
    if map.len() != count {
        return Err(bad());
    }
    let mut ids = std::collections::BTreeSet::new();
    for (serial, tid) in &map {
        if !crate::pilot_usb::local(serial)
            || !ids.insert(crate::pilot_usb::valid_transport(tid).ok_or_else(bad)?)
        {
            return Err(bad());
        }
    }
    Ok(map)
}

impl Options<'_> {
    fn validate(&self) -> io::Result<()> {
        let mode_ok = if self.demo {
            self.runs == 0
                && self.serials.is_empty()
                && self.expected.is_none_or(BTreeMap::is_empty)
        } else {
            (1..=20).contains(&self.serials.len())
                && self.runs > 0
                && self.runs <= 1000
                && u64::from(self.runs) <= self.duration
        };
        if !mode_ok || !(1..=86400).contains(&self.duration) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(())
    }
}

type Trial = thread::JoinHandle<Result<(String, String), &'static str>>;
type Poll = thread::JoinHandle<Option<bool>>;

fn collect(job: Trial, events: &mut Events, lost: &mut u32) -> io::Result<()> {
    match job.join() {
        Ok(Ok((status, hash)))
            if matches!(
                status.as_str(),
                "succeeded" | "failed" | "partial" | "cancelled"
            ) =>
        {
            events.emit("run", json!({"status":status,"run_sha256":hash}))
        }
        _ => {
            *lost += 1;
            Ok(())
        }
    }
}

/// The USB implementation is injected so the supervisor can be exercised
/// against deterministic test sources without any live ADB reads.
pub fn record(
    opts: Options<'_>,
    presence: fn(&str) -> Option<bool>,
    diagnose: fn(&Path, &str, &[String]) -> Result<String, &'static str>,
) -> io::Result<Value> {
    opts.validate()?;
    if !opts.demo {
        let current = crate::pilot_usb::targets(&crate::scan(false)?, opts.serials)
            .map_err(io::Error::other)?;
        if opts.expected.is_some_and(|targets| targets != &current) {
            return Err(io::Error::other(
                "Подключение изменилось. Обновите выбор устройств.",
            ));
        }
    }
    let out = opts.out;
    let app = std::env::current_exe()?
        .with_file_name(format!("droidhub{}", std::env::consts::EXE_SUFFIX));
    if !app.is_file() {
        return Err(io::Error::other("Не найден DroidHub рядом с droidhub-core"));
    }
    let mut command = Command::new(app);
    command
        .arg("--pilot-window")
        .arg(opts.duration.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    if opts.demo {
        command.arg("--demo");
    }
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    #[cfg(windows)]
    let _ = &mut dir;
    dir.create(out)?;
    // Preserve partial logs on all failures, including abnormal shutdown.
    let log = out.join("pilot.jsonl");
    let file = File::create_new(&log)?;
    let path = out.join("runs.sqlite3");
    if !opts.demo {
        File::create_new(&path)?;
        crate::journal::Journal::open(&path).map_err(io::Error::other)?;
    }
    let mut child = Window(command.spawn()?);
    let mut watch = Watch::new(child.0.id());
    let start = Instant::now();
    let mut events = Events {
        file,
        start,
        demo: opts.demo,
    };
    events.emit("start", json!({}))?;
    let duration = Duration::from_secs(opts.duration);
    let mut next_sample = Duration::ZERO;
    let mut next_poll = Duration::ZERO;
    let mut edges = Edges::default();
    let mut poll: Option<Poll> = None;
    let mut run: Option<Trial> = None;
    let (mut started, mut lost, mut gaps, mut samples) = (0u32, 0u32, 0u32, 0u32);
    let mut stopped = None;
    let mut last_rss = None;
    loop {
        let elapsed = start.elapsed();
        if stopped.is_none() {
            if let Some(status) = child.0.try_wait()? {
                stopped = Some((status, elapsed));
            } else if elapsed >= duration + Duration::from_secs(60) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Окно не завершилось штатно. Сохранён неполный журнал.",
                ));
            }
        }
        if stopped.is_none() && elapsed >= next_sample {
            if let Some(mb) = watch.sample() {
                events.emit("sample", json!({"rss_mb":mb}))?;
                samples += 1;
                last_rss = Some(elapsed);
            }
            next_sample = elapsed + Duration::from_secs((opts.duration / 10).clamp(1, 60));
        }
        if poll.as_ref().is_some_and(|job| job.is_finished()) {
            let state = poll.take().unwrap().join().unwrap_or(None);
            if state.is_none() {
                gaps += 1;
            }
            if let Some(edge) = edges.observe(state) {
                events.emit(edge, json!({}))?;
            }
        }
        if run.as_ref().is_some_and(|job| job.is_finished()) {
            collect(run.take().unwrap(), &mut events, &mut lost)?;
        }
        if stopped.is_some() || elapsed >= duration {
            if stopped.is_some() && run.is_none() && poll.is_none() {
                break;
            }
        } else if !opts.demo {
            if poll.is_none() && elapsed >= next_poll {
                let track = opts.serials[0].clone();
                poll = Some(thread::spawn(move || presence(&track)));
                next_poll = elapsed + Duration::from_secs(2);
            }
            if run.is_none() && started < opts.runs && elapsed >= duration * started / opts.runs {
                started += 1;
                let mut bytes = [0u8; 16];
                getrandom::fill(&mut bytes)
                    .map_err(|_| io::Error::other("Нет генератора случайных чисел"))?;
                let id = format!("pilot-{:032x}", u128::from_le_bytes(bytes));
                let db = path.clone();
                let targets = opts.serials.to_vec();
                run = Some(thread::spawn(move || {
                    diagnose(&db, &id, &targets).map(|status| (status, pilot::fingerprint(&id)))
                }));
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    let (status, at) = stopped.unwrap();
    let early = at < duration;
    let crashed = !status.success();
    let remaining = watch.remaining();
    let complete = remaining.is_some()
        && (!early || crashed)
        && last_rss.is_some_and(|t| at.saturating_sub(t) < Duration::from_secs(125));
    if complete {
        events.emit(
            "shutdown",
            json!({"crashes":u8::from(crashed),"lost_runs":lost,"remaining_children":remaining}),
        )?;
    }
    events.file.sync_all()?;
    drop(events);
    let soak = pilot::report(&log, 600.)?;
    let mut result = json!({"synthetic":opts.demo,"rss_samples":samples,"usb_poll_gaps":gaps,"runs_started":started,"runs_requested":opts.runs,
        "duration_sec":at.as_secs_f64(),"has_shutdown":complete,"early_exit":early,"crashes":u8::from(crashed),"lost_runs":lost,"remaining_children":remaining,"soak_report":soak});
    if !opts.demo {
        result["sqlite_audit"] = pilot::audit(&log, &path)?;
    }
    result["recording_ok"] = json!(
        complete
            && !crashed
            && !early
            && lost == 0
            && remaining == Some(0)
            && started == opts.runs
            && (opts.demo || result["sqlite_audit"]["match"] == true)
    );
    serde_json::to_writer_pretty(File::create_new(out.join("report.json"))?, &result)?;
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_is_bounded_unique_and_specific_to_the_mode() {
        let valid = br#"[["A","12"],["B","13"]]"#;
        assert_eq!(selection(&valid[..], false).unwrap()["B"], "13");
        assert!(selection(&valid[..], true).is_err());
        assert!(selection(&b"[]"[..], true).unwrap().is_empty());
        for invalid in [
            r#"[]"#,
            r#"[["A","1"],["A","2"]]"#,
            r#"[["A","1"],["B","1"]]"#,
            r#"[["A","0"]]"#,
            r#"[["host:5037","1"]]"#,
            "{}",
            "null",
        ] {
            assert!(selection(invalid.as_bytes(), false).is_err());
        }
        assert!(selection(format!("[]{}", " ".repeat(32768)).as_bytes(), true).is_err());
    }
    #[test]
    fn a_gap_does_not_invent_transitions() {
        let mut edges = Edges::default();
        let events: Vec<_> = [
            Some(true),
            None,
            Some(false),
            Some(false),
            None,
            Some(true),
            Some(false),
            Some(true),
        ]
        .into_iter()
        .filter_map(|s| edges.observe(s))
        .collect();
        assert_eq!(events, ["disconnect", "reconnect"]);
    }
    #[test]
    fn demo_never_accepts_usb_targets() {
        let targets = ["one".to_owned()];
        let mut opts = Options {
            out: Path::new("x"),
            duration: 60,
            runs: 0,
            serials: &targets,
            demo: true,
            expected: None,
        };
        assert!(opts.validate().is_err());
        opts.demo = false;
        assert!(opts.validate().is_err());
        opts.runs = 5;
        assert!(opts.validate().is_ok());
        opts.duration = 0;
        assert!(opts.validate().is_err());
    }
}
