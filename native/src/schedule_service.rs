//! Optional background scheduler. The foreground and background runners share
//! scheduler.lock. Only the detached process owns the additional control files.
use crate::{monitor, paths::storage_dir, schedule, scheduler};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const LIMIT: u64 = 65536;
const STATE: &str = "schedule-background.json";
const LOGIN: &str = "schedule-login.json";
const INVALID: &str = "Проверьте файл расписания и права доступа.";
const CHANGED: &str = "Файл расписания изменился. Проверьте и разрешите запуск заново.";
const BUSY: &str = "Планировщик уже работает или занят.";
const START: &str = "Фоновое наблюдение не запустилось. Проверьте журнал и другие экземпляры.";
fn error(s: &'static str) -> io::Error {
    io::Error::other(s)
}
fn read(path: &Path) -> io::Result<Vec<u8>> {
    if !path.is_file() {
        return Err(error(INVALID));
    }
    let mut raw = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > LIMIT {
        return Err(error(INVALID));
    }
    Ok(raw)
}
pub fn read_config(path: &Path) -> io::Result<Vec<u8>> {
    let raw = read(path).map_err(|_| error(INVALID))?;
    schedule::parse_autonomy(&raw).map_err(error)?;
    Ok(raw)
}
fn save(path: &Path, data: &Value) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or_else(|| error(INVALID))?)?;
    serde_json::to_writer(&mut file, data)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}
fn digest(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}
fn arm(root: &Path, path: &Path, raw: &[u8]) -> io::Result<()> {
    if !path.is_absolute() || read_config(path)? != raw {
        return Err(error(CHANGED));
    }
    let name = path.to_str().ok_or_else(|| error(INVALID))?;
    fs::create_dir_all(root)?;
    let record = json!({"version":1,"path":name,"sha256":digest(raw)});
    if record.to_string().len() > LIMIT as usize {
        return Err(error(INVALID));
    }
    save(&root.join(LOGIN), &record)
}
fn approved(root: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = root.join(LOGIN);
    if !file.try_exists()? {
        return Ok(None);
    }
    let v: Value = serde_json::from_slice(&read(&file)?).map_err(|_| error(INVALID))?;
    let path = Path::new(v["path"].as_str().ok_or_else(|| error(INVALID))?);
    if !path.is_absolute() || v["version"] != 1 {
        return Err(error(INVALID));
    }
    let raw = read_config(path)?;
    if v["sha256"] != digest(&raw) {
        return Err(error(CHANGED));
    }
    Ok(Some(raw))
}
pub fn enable_login(path: &Path, raw: &[u8]) -> io::Result<()> {
    arm(&storage_dir(), path, raw)
}
pub fn login_enabled() -> bool {
    storage_dir().join(LOGIN).is_file()
}
pub fn disable_login() -> io::Result<()> {
    match fs::remove_file(storage_dir().join(LOGIN)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}
pub fn resume_login() -> io::Result<()> {
    if let Some(raw) = approved(&storage_dir())? {
        if !running()? {
            start(&raw)?;
        }
    }
    Ok(())
}
pub fn running() -> io::Result<bool> {
    monitor::running(&storage_dir().join(STATE))
}
fn snapshot(path: &Path) -> io::Result<Value> {
    let value: Value = serde_json::from_slice(&read(path)?).map_err(|_| error(INVALID))?;
    if value["version"] != 1 || !value["generation"].is_string() {
        return Err(error(INVALID));
    }
    Ok(value)
}
fn plan_stamp(generation: &str, raw: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(generation.as_bytes());
    hash.update(raw);
    format!("{:x}", hash.finalize())
}

fn active_snapshot(root: &Path) -> io::Result<Value> {
    let path = root.join(STATE);
    if monitor::running(&path)? {
        let mut v = snapshot(&path)?;
        if monitor::running(&path)? {
            v["running"] = true.into();
            return Ok(v);
        }
    }
    Ok(json!({"running":false}))
}

fn public_state(mut state: Value) -> Value {
    if let Some(fields) = state.as_object_mut() {
        fields.remove("generation");
        fields.remove("plan_stamp");
    }
    state
}

pub fn status() -> io::Result<Value> {
    active_snapshot(&storage_dir()).map(public_state)
}
fn rows_match(state: &Value, plan: &schedule::Config) -> bool {
    if state["running"] != true {
        return true;
    }
    let devices = &plan.health.devices;
    if state["jobs"] != plan.jobs.len() || state["devices"] != devices.len() {
        return false;
    }
    let report = &state["latest"];
    if report.is_null() {
        return true;
    }
    let Some(rows) = report["jobs"].as_array() else {
        return false;
    };
    for (i, row) in rows.iter().enumerate() {
        let Some(job) = plan.jobs.get(i) else {
            return false;
        };
        let Some(position) = devices.iter().position(|s| s == &job.serial) else {
            return false;
        };
        if row["index"] != i + 1 || row["device_index"] != position + 1 {
            return false;
        }
    }
    if let Some(health) = report["health"]["devices"].as_array() {
        if health.len() > devices.len()
            || health.iter().enumerate().any(|(i, r)| r["index"] != i + 1)
        {
            return false;
        }
    }
    true
}

// Only resolve identities locally. Never use a path from the worker snapshot,
// and never treat a job count or a device index as proof of identity.
fn resolve_plan(root: &Path, state: &Value, verified: Option<&[u8]>) -> Option<schedule::Config> {
    let parse = |raw: &[u8]| {
        if state["running"] == true {
            let generation = state["generation"].as_str()?;
            if generation.is_empty() || state["plan_stamp"] != plan_stamp(generation, raw) {
                return None;
            }
        }
        schedule::parse_autonomy(raw)
            .ok()
            .filter(|config| rows_match(state, config))
    };
    if state["running"] == true {
        if state.get("plan_stamp").and_then(Value::as_str).is_none() {
            return None;
        }
        if let Some(config) = verified.and_then(parse) {
            return Some(config);
        }
    }
    if let Ok(Some(raw)) = approved(root) {
        if let Some(config) = parse(&raw) {
            return Some(config);
        }
    }
    parse(&read(&root.join("autonomy.json")).ok()?)
}

pub fn desktop_status(verified: Option<&[u8]>) -> io::Result<(Value, Option<schedule::Config>)> {
    let root = storage_dir();
    let state = active_snapshot(&root)?;
    let config = resolve_plan(&root, &state, verified);
    // Disk reads can outlive a worker. Discard its identities on replacement.
    let latest = active_snapshot(&root)?;
    let unchanged = state["generation"] == latest["generation"]
        && state["plan_stamp"] == latest["plan_stamp"]
        && state["running"] == latest["running"];
    let config = config.filter(|c| unchanged && rows_match(&latest, c));
    Ok((public_state(latest), config))
}
pub fn stop() -> io::Result<()> {
    let path = storage_dir().join(STATE);
    if !monitor::running(&path)? {
        return Ok(());
    }
    let signal = monitor::control(&path, ".stop")?;
    signal.try_lock().map_err(|_| error(BUSY))?;
    let deadline = Instant::now() + Duration::from_secs(45);
    while monitor::running(&path)? {
        if Instant::now() >= deadline {
            return Err(error("Остановка не подтверждена. Проверьте состояние."));
        }
        thread::sleep(Duration::from_millis(80));
    }
    Ok(())
}

pub fn start(raw: &[u8]) -> io::Result<()> {
    schedule::parse_autonomy(raw).map_err(error)?;
    let path = storage_dir().join(STATE);
    if monitor::running(&path)? {
        return Err(error(BUSY));
    }
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|_| error(START))?;
    let generation = digest(&nonce);
    let mut cmd = Command::new(std::env::current_exe()?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .arg("--schedule-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let sent = (|| {
        let mut pipe = child.stdin.take().ok_or_else(|| error(START))?;
        pipe.write_all(&nonce)?;
        pipe.write_all(raw)
    })();
    let deadline = Instant::now() + Duration::from_secs(10);
    while sent.is_ok() && Instant::now() < deadline {
        if child.try_wait()?.is_some() {
            return Err(error(START));
        }
        if snapshot(&path).is_ok_and(|v| v["generation"] == generation) && monitor::running(&path)?
        {
            thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        thread::sleep(Duration::from_millis(60));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(error(START))
}

// The scheduler task can be busy with ADB or an alert. Its controller remains
// responsive and signals cancellation before waiting for that task to exit.
pub(crate) fn worker() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut nonce = [0u8; 16];
    input.read_exact(&mut nonce)?;
    let mut raw = Vec::new();
    input.take(LIMIT + 1).read_to_end(&mut raw)?;
    let config = schedule::parse_autonomy(&raw).map_err(error)?;
    let root = storage_dir();
    fs::create_dir_all(&root)?;
    let path = root.join(STATE);
    let signal = monitor::control(&path, ".stop")?;
    // Serialize publishers separately so an orphaned snapshot from a crash
    // cannot become live again when the next worker acquires the public lock.
    let publisher = monitor::control(&path, ".start")?;
    publisher.try_lock().map_err(|_| error(BUSY))?;
    let lock = monitor::control(&path, ".lock")?;
    if monitor::locked(&lock)? || monitor::locked(&signal)? {
        return Err(error(BUSY));
    }
    let mut state = json!({"version":1,"generation":digest(&nonce),"poll_seconds":config.health.poll_seconds,
        "jobs":config.jobs.len(),"devices":config.health.devices.len(),"check_hub":config.check_hub,"telegram":config.telegram,"latest":null});
    state["plan_stamp"] = json!(plan_stamp(&digest(&nonce), &raw));
    save(&path, &state)?;
    let handle = scheduler::start(config).map_err(error)?;
    lock.try_lock().map_err(|_| error(BUSY))?;
    let result = loop {
        if monitor::locked(&signal)? {
            handle.stop();
            while !handle.finished() {
                thread::sleep(Duration::from_millis(80));
            }
            break Ok(());
        }
        if handle.finished() {
            break Err(error(START));
        }
        if let Some(report) = handle.latest() {
            if state["latest"] != report {
                state["latest"] = report;
                save(&path, &state)?;
            }
        }
        thread::sleep(Duration::from_millis(200));
    };
    let _ = fs::remove_file(path);
    result
}

#[cfg(test)]
mod tests {
    const PLAN: &[u8] = br#"{"schedules":[{"id":"daily","serial":"PHONE","scenario":"readiness","every_seconds":3600}]}"#;

    #[test]
    fn background_identity_requires_exact_bytes_and_worker_generation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut state = json!({"running":true,"jobs":1,"devices":1,"generation":"worker1","plan_stamp":plan_stamp("worker1", PLAN)});
        let matched = resolve_plan(root, &state, Some(PLAN)).unwrap();
        assert_eq!(matched.jobs[0].serial, "PHONE");
        let mut report = state.clone();
        report["latest"] = json!({"jobs":[{"index":1,"device_index":1}]});
        assert!(rows_match(&report, &matched));
        report["latest"]["jobs"][0]["device_index"] = json!(2);
        assert!(!rows_match(&report, &matched));
        report["latest"] = json!({"jobs":[],"health":{"devices":[{"index":2}]}});
        assert!(!rows_match(&report, &matched));
        let other = String::from_utf8(PLAN.to_vec())
            .unwrap()
            .replace("PHONE", "OTHER");
        for raw in [other.as_bytes(), &[PLAN, b" "].concat()] {
            assert!(resolve_plan(root, &state, Some(raw)).is_none());
        }
        let public = public_state(state.clone());
        assert_eq!(public, json!({"running":true,"jobs":1,"devices":1}));
        assert!(resolve_plan(root, &public, Some(PLAN)).is_none());
        state["devices"] = json!(2);
        assert!(resolve_plan(root, &state, Some(PLAN)).is_none());
        state["devices"] = json!(1);
        state["generation"] = json!("worker2");
        assert!(resolve_plan(root, &state, Some(PLAN)).is_none());
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    }

    #[test]
    fn reopening_uses_only_an_approved_or_standard_plan_without_starting_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = json!({"running":true,"jobs":1,"devices":1,"generation":"g","plan_stamp":plan_stamp("g", PLAN)});
        let stopped = json!({"running":false});
        let file = root.join("custom.json");
        fs::write(&file, PLAN).unwrap();
        assert!(resolve_plan(root, &state, None).is_none());
        assert!(resolve_plan(root, &stopped, Some(PLAN)).is_none());
        arm(root, &file, PLAN).unwrap();
        for snapshot in [&state, &stopped] {
            assert_eq!(
                resolve_plan(root, snapshot, None).unwrap().jobs[0].id,
                "daily"
            );
        }
        fs::write(&file, [PLAN, b" "].concat()).unwrap();
        assert!(resolve_plan(root, &state, None).is_none());
        assert!(resolve_plan(root, &stopped, None).is_none());
        fs::write(root.join("autonomy.json"), PLAN).unwrap();
        assert!(resolve_plan(root, &state, None).is_some());
        assert!(resolve_plan(root, &stopped, None).is_some());
        assert!(!root.join(STATE).exists());
        assert!(!root.join("native-runs.sqlite3").exists());
    }
    use super::*;
    #[test]
    fn login_is_opt_in_and_requires_the_approved_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = root.join("план с пробелами.json");
        let raw = br#"{"watchdog":{"devices":["PRIVATE"]}}"#;
        fs::write(&file, raw).unwrap();
        assert_eq!(approved(root).unwrap(), None);
        assert!(arm(root, &file, b"{}").is_err());
        arm(root, &file, raw).unwrap();
        assert_eq!(approved(root).unwrap().unwrap(), raw);
        assert!(!fs::read_to_string(root.join(LOGIN))
            .unwrap()
            .contains("PRIVATE"));
        fs::write(
            &file,
            br#"{"watchdog":{"devices":["PRIVATE"],"telegram":true}}"#,
        )
        .unwrap();
        assert!(approved(root).is_err());
        fs::remove_file(file).unwrap();
        assert!(approved(root).is_err());
    }
}
