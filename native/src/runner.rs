use crate::{
    diagnostics,
    journal::Journal,
    usb::{valid_package, Device, Session},
};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn path() -> PathBuf {
    crate::paths::storage_dir().join("native-runs.sqlite3")
}

struct Plan {
    request: Value,
    session: Session,
    created: std::time::Instant,
    wall: std::time::SystemTime,
}
fn valid_age(monotonic: std::time::Duration, wall: Option<std::time::Duration>) -> bool {
    let limit = std::time::Duration::from_secs(60);
    monotonic < limit && wall.is_some_and(|elapsed| elapsed < limit)
}
impl Plan {
    fn check(&self) -> Result<()> {
        if !valid_age(self.created.elapsed(), self.wall.elapsed().ok()) {
            return Err("План устарел. Повторите проверку USB.".into());
        }
        self.session.check()?;
        Ok(())
    }
}
#[test]
fn plan_cannot_outlive_suspend_clock_jump_or_worker_start() {
    use std::time::Duration as D;
    let short = D::from_millis(59_999);
    assert!(valid_age(short, Some(short)));
    assert!(!valid_age(short, Some(D::from_secs(60))));
    assert!(!valid_age(D::from_secs(60), Some(short)));
    assert!(!valid_age(D::ZERO, None));
    assert!(!valid_age(D::ZERO, Some(D::from_secs(3600))));
}
static PLAN: std::sync::Mutex<Option<Plan>> = std::sync::Mutex::new(None);

fn identity(req: &Value) -> Value {
    json!([
        req["scenario"],
        req["version"],
        req["params"],
        req["bindings"],
        req["parent_run_id"],
        req["excluded"]
    ])
}

pub fn validate(req: &Value) -> Result<()> {
    crate::journal::validate_exclusions(req)?;
    let p = &req["params"];
    let valid = match req["scenario"].as_str() {
        Some("phone_geo_setup") => {
            p["region"].as_str().is_some_and(crate::region::supported)
                && p.get("check_network").is_none_or(Value::is_boolean)
        }
        Some("phone_diagnostics" | "settings_check") => p == &json!({}),
        Some("full_diagnostics") => {
            p["check_control"].is_boolean() && p["min_battery"].as_u64().is_some_and(|v| v <= 100)
        }
        Some("readiness") => p["min_battery"].as_u64().is_some_and(|x| x <= 100),
        Some("usb_diagnostics") => p["check_frame"].is_boolean(),
        Some("package_check") => p["package"].as_str().is_some_and(valid_package),
        _ => false,
    };
    let (version, count) = match req["scenario"].as_str() {
        Some("phone_diagnostics" | "settings_check") => ("1.0.0", 0),
        Some("full_diagnostics") => ("1.1.0", 2),
        Some("phone_geo_setup") => ("1.0.0", 1 + usize::from(p.get("check_network").is_some())),
        _ => ("1.0.0", 1),
    };
    if !valid || req["version"] != version || p.as_object().is_none_or(|m| m.len() != count) {
        return Err("Проверьте параметры и версию сценария".into());
    }
    let devices = req["bindings"].as_object().ok_or("Нет устройств")?;
    if devices.is_empty() {
        return Err("Выберите устройство".into());
    }
    let mut ids = std::collections::BTreeSet::new();
    for (serial, tid) in devices {
        if !crate::pilot_usb::local(serial)
            || tid
                .as_str()
                .and_then(crate::pilot_usb::valid_transport)
                .is_none_or(|id| !ids.insert(id))
        {
            return Err("Недопустимый идентификатор USB".into());
        }
    }
    Ok(())
}

fn confirm(req: &Value) -> Result<()> {
    validate(req)?;
    for (serial, tid) in req["bindings"].as_object().unwrap() {
        Device::new(serial, tid.as_str().unwrap()).read("transport", &Value::Null)?;
    }
    Ok(())
}

// Explicit unlock also releases a descriptor briefly inherited during concurrent fork/exec.
struct QueueGuard(File);
impl Drop for QueueGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}
fn lock(path: &Path) -> io::Result<QueueGuard> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    file.try_lock().map_err(io::Error::from)?;
    Ok(QueueGuard(file))
}

// A worker keeps this file locked from before enqueue until after finish.
// A missing worker is settled, never redispatched from stored parameters.
struct WorkerLease {
    file: Option<File>,
    path: PathBuf,
}
fn lease_path(path: &Path, id: &str) -> Result<PathBuf> {
    let Some((stamp, pid)) = id.strip_prefix("rust-").and_then(|v| v.split_once('-')) else {
        return Err("Некорректный ID фонового запуска".into());
    };
    if [stamp, pid]
        .iter()
        .any(|part| part.is_empty() || part.len() > 32 || !part.bytes().all(|c| c.is_ascii_digit()))
    {
        return Err("Некорректный ID фонового запуска".into());
    }
    Ok(path.with_extension(format!("{id}.lease")))
}
impl WorkerLease {
    fn new(path: &Path, id: &str) -> Result<Self> {
        let path = lease_path(path, id)?;
        let file = File::create_new(&path)?;
        file.try_lock().map_err(io::Error::from)?;
        Ok(Self {
            file: Some(file),
            path,
        })
    }
}
impl Drop for WorkerLease {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}
fn recover_workers(path: &Path, db: &Journal, own: Option<&str>) -> Result<()> {
    for id in db.managed_runs()? {
        if own == Some(id.as_str()) {
            continue;
        }
        let lease = lease_path(path, &id)?;
        match File::options().write(true).open(&lease) {
            Ok(file) => match file.try_lock() {
                Err(std::fs::TryLockError::WouldBlock) => continue,
                Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
                Ok(()) => {
                    db.finish(&id)?;
                    drop(file);
                    let _ = std::fs::remove_file(lease);
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                db.finish(&id)?;
            }
            Err(e) => return Err(e.into()),
        }
    }
    db.recover()?;
    Ok(())
}

fn wait_turn(path: &Path, db: &Journal, id: &str, check: impl Fn() -> bool) -> Result<bool> {
    let mut next_recovery = std::time::Instant::now();
    loop {
        if db.status(id)? != "queued" {
            return Ok(false);
        }
        if !check() {
            db.invalidate_waiter(id)?;
            return Ok(false);
        }
        match lock(path) {
            Ok(_guard) => {
                if std::time::Instant::now() >= next_recovery {
                    recover_workers(path, db, Some(id))?;
                    next_recovery = std::time::Instant::now() + std::time::Duration::from_secs(2);
                }
                if db.admit(id)? {
                    return Ok(true);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

pub fn resume(path: &Path) -> Result<Option<String>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let db = Journal::open(path)?;
    if let Ok(_guard) = lock(path) {
        recover_workers(path, &db, None)?;
    }
    Ok(db.active_native()?)
}

#[test]
fn resume_keeps_live_worker_but_recovers_orphan() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("runs.sqlite3");
    assert!(resume(&path).unwrap().is_none());
    assert!(!path.exists());
    let owner = lock(&path).unwrap();
    // Simulate the short window in which a concurrently spawned child holds a copy.
    #[cfg(unix)]
    let _inherited = owner.0.try_clone().unwrap();
    let db = Journal::open(&path).unwrap();
    db.begin("rust-live",&json!({"scenario":"readiness","version":"1.0.0","params":{"min_battery":20},"bindings":{"a":"1"}})).unwrap();
    assert_eq!(resume(&path).unwrap().as_deref(), Some("rust-live"));
    assert_eq!(db.status("rust-live").unwrap(), "running");
    drop(owner);
    assert!(resume(&path).unwrap().is_none());
    assert_eq!(db.status("rust-live").unwrap(), "failed");
}

pub(crate) fn scheduled(
    req: &Value,
    session: Session,
    allowed: impl Fn() -> bool,
) -> Result<Value> {
    if !matches!(
        req["scenario"].as_str(),
        Some("readiness" | "usb_diagnostics" | "full_diagnostics" | "package_check")
    ) || req["params"]["check_control"] == true
    {
        return Err("Для расписания доступна только диагностика".into());
    }
    let plan = Plan {
        request: identity(req),
        session,
        created: std::time::Instant::now(),
        wall: std::time::SystemTime::now(),
    };
    confirm(req)?;
    launch(req, plan, allowed)
}

fn launch(req: &Value, plan: Plan, allowed: impl Fn() -> bool) -> Result<Value> {
    if plan.request != identity(req) {
        return Err("План устарел".into());
    }
    plan.check()?;
    if !allowed() {
        return Err("Проверка отменена".into());
    }
    let mut cmd = Command::new(std::env::current_exe()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .arg("--native-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    serde_json::to_writer(&mut input, req)?;
    writeln!(input)?;
    let mut reader = BufReader::new(output);
    let mut reply = String::new();
    reader.read_line(&mut reply)?;
    if reply.trim() != "READY" {
        return Ok(serde_json::from_str(&reply)?);
    }
    plan.check()?;
    if !allowed() {
        return Err("Проверка отменена".into());
    }
    writeln!(input, "GO")?;
    drop(input);
    reply.clear();
    reader.read_line(&mut reply)?;
    Ok(serde_json::from_str(&reply)?)
}
pub fn handle(req: &Value) -> Result<Value> {
    match req["op"].as_str() {
        Some("plan") => {
            validate(req)?;
            let session = Session::open()?;
            confirm(req)?;
            session.check()?;
            *PLAN.lock().unwrap() = Some(Plan {
                request: identity(req),
                session,
                created: std::time::Instant::now(),
                wall: std::time::SystemTime::now(),
            });
            Ok(json!({"instance":"native-usb","request":req}))
        }
        Some("start") => {
            validate(req)?;
            if req["instance"] != "native-usb" {
                return Err("Повторите проверку USB".into());
            }
            let plan = PLAN
                .lock()
                .unwrap()
                .take()
                .ok_or("Повторите проверку подключения")?;
            launch(req, plan, || true)
        }
        Some("status" | "cancel") => {
            let id = req["run_id"].as_str().ok_or("Нет ID")?;
            let path = path();
            let db = Journal::open(&path)?;
            if let Ok(_guard) = lock(&path) {
                recover_workers(&path, &db, None)?;
            }
            if req["op"] == "cancel" {
                Ok(json!({"cancel":db.cancel(id)?}))
            } else {
                Ok(json!({"status":db.status(id)?}))
            }
        }
        _ => Err("Неизвестная операция".into()),
    }
}

fn dispatch<T: Sync>(
    items: &[T],
    limit: usize,
    run: impl Fn(&T) -> std::result::Result<(), String> + Sync,
) -> std::result::Result<(), String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let mut jobs = Vec::new();
        for _ in 0..limit.clamp(1, 4).min(items.len()) {
            jobs.push(scope.spawn(|| {
                while let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Err(e) = run(item) {
                        next.store(items.len(), Ordering::Relaxed);
                        return Err(e);
                    }
                }
                Ok(())
            }));
        }
        let mut result = Ok(());
        for job in jobs {
            if let Err(e) = job
                .join()
                .unwrap_or_else(|_| Err("Сбой потока диагностики".into()))
            {
                result = Err(e)
            }
        }
        result
    })
}

pub(crate) fn worker(path: PathBuf, source: impl Read, mut out: impl Write) -> Result<()> {
    let mut input = BufReader::new(source.take(1024 * 1024));
    let mut line = String::new();
    input.read_line(&mut line)?;
    let req: Value = serde_json::from_str(&line)?;
    if req["op"] != "start" || req["instance"] != "native-usb" {
        return Err("Не подтверждён запуск".into());
    }
    validate(&req)?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    let db = Journal::open(&path)?;
    let session = Session::open()?;
    confirm(&req)?;
    writeln!(out, "READY")?;
    out.flush()?;
    line.clear();
    input.read_line(&mut line)?;
    if line.trim() != "GO" {
        return Err("Отмена подтверждения".into());
    }
    session.check()?;
    let id = format!(
        "rust-{}-{}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
        std::process::id()
    );
    let _lease = WorkerLease::new(&path, &id)?;
    if let Err(e) = db.enqueue(&id, &req) {
        if let Some(previous) = db.previous_request(&req)? {
            writeln!(out, "{}", json!({"run_id":previous,"reused":true}))?;
            return Ok(());
        }
        return Err(e.into());
    }
    let db = std::sync::Mutex::new(db);
    let response = json!({"run_id":id});
    let result = (|| -> Result<()> {
        writeln!(out, "{response}")?;
        out.flush()?;
        {
            let journal = db.lock().map_err(|_| "Журнал недоступен")?;
            if !wait_turn(&path, &journal, &id, || session.check().is_ok())? {
                return Ok(());
            }
        }
        if session.check().is_err() {
            let journal = db.lock().map_err(|_| "Журнал недоступен")?;
            for serial in req["bindings"].as_object().unwrap().keys() {
                journal.record(&id,serial,&json!({"device_id":serial,"status":"failed","route":"usb","code":"USB_SESSION_CHANGED","safe_retry":false,"steps":[]}))?;
            }
            return Ok(());
        }
        let items: Vec<_> = req["bindings"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(serial, tid)| (serial, Device::new(serial, tid.as_str().unwrap())))
            .collect();
        let limit = if matches!(
            req["scenario"].as_str(),
            Some("settings_check" | "phone_geo_setup")
        ) || req["params"]["check_control"] == true
        {
            1
        } else {
            crate::journal::TARGET_WORKERS
        };
        dispatch(&items, limit, |&(serial, ref device)| {
            let params = &req["params"];
            let name = req["scenario"].as_str().unwrap();
            let probe = |step: &str| {
                session.check()?;
                let data = device.read(step, params)?;
                session.check()?;
                Ok(data)
            };
            let stop = || db.lock().map_or(true, |j| j.cancelled(&id).unwrap_or(true));
            let progress = |steps: &[Value]| -> std::result::Result<(), String> {
                db.lock()
                    .map_err(|_| "Журнал недоступен")?
                    .progress(&id, serial, steps)
                    .map_err(|e| e.to_string())
            };
            let settings = |embedded| {
                settings_with_progress(
                    device,
                    serial,
                    &session,
                    &path.with_file_name("device-input"),
                    embedded,
                    stop,
                    progress,
                )
            };
            let mut result = if name == "phone_geo_setup" {
                let region = params["region"].as_str().unwrap();
                let mut lease = None;
                crate::region::run(
                    serial,
                    params["check_network"] == true,
                    |step| {
                        let read = |key: &str| {
                            if stop() {
                                return Err("CANCELLED");
                            }
                            session.check()?;
                            let bytes = device.read_in_session(key, params, Some(&session));
                            session.check()?;
                            if stop() {
                                return Err("CANCELLED");
                            }
                            bytes
                        };
                        match step {
                            "transport" => read("transport").map(|_| ()),
                            "env_setup" => {
                                if stop() {
                                    return Err("CANCELLED");
                                }
                                let owned = crate::input::claim(
                                    &path.with_file_name("device-input"),
                                    serial,
                                )
                                .map_err(|_| "INPUT_BUSY_OR_PENDING")?;
                                crate::region::apply(
                                    device,
                                    region,
                                    &session,
                                    lease.insert(owned),
                                    stop,
                                )
                            }
                            "network_preflight" => crate::region::verify_country(
                                &path.with_file_name("network-module.sqlite3"),
                                serial,
                                region,
                                read,
                            ),
                            _ => Err("PROBE_FAILED"),
                        }
                    },
                    progress,
                )?
            } else if name == "settings_check" {
                settings(false)?
            } else {
                let failed = std::cell::Cell::new(false);
                let mut error = None;
                let mut notify = |step: &Value| {
                    if let Err(e) = progress(std::slice::from_ref(step)) {
                        failed.set(true);
                        error = Some(e);
                    }
                };
                let interrupted = || failed.get() || stop();
                let result = if matches!(name, "phone_diagnostics" | "full_diagnostics") {
                    crate::phone::run_observed(
                        name,
                        serial,
                        params,
                        probe,
                        interrupted,
                        &mut notify,
                    )
                } else {
                    diagnostics::run_observed(name, serial, params, probe, interrupted, &mut notify)
                };
                if let Some(e) = error {
                    return Err(e);
                }
                result
            };
            if params["check_control"] == true && control_allowed(&result) {
                let control = settings(true)?;
                merge_control(&mut result, control);
            }
            db.lock()
                .map_err(|_| "Журнал недоступен")?
                .record(&id, serial, &result)
                .map_err(|e| e.to_string())
        })?;
        Ok(())
    })();
    db.into_inner()
        .unwrap_or_else(|e| e.into_inner())
        .finish(&id)?;
    result
}
pub fn entry() {
    if let Err(e) = worker(path(), io::stdin(), io::stdout()) {
        let _ = writeln!(io::stdout(), "{}", json!({"error":e.to_string()}));
    }
}
#[test]
fn rejects_bad_request_before_connect() {
    let mut req = json!({"scenario":"package_check","params":{"package":"com.x;echo"},"bindings":{"A":"7"},"version":"1.0.0"});
    assert!(validate(&req).is_err());
    req["params"]["package"] = json!("com.android.settings");
    assert!(validate(&req).is_ok());
    for invalid in [
        json!({}),
        json!({"A":"0"}),
        json!({"A":"07"}),
        json!({"A":"7","B":"7"}),
        json!({"emulator-5554":"1"}),
    ] {
        req["bindings"] = invalid;
        assert!(validate(&req).is_err());
    }
}

#[test]
fn bounded_dispatch_visits_every_target_once() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Barrier,
    };
    let calls: Vec<_> = (0..51).map(|_| AtomicUsize::new(0)).collect();
    let running = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    let barrier = Barrier::new(4);
    dispatch(&(0..51usize).collect::<Vec<_>>(), 100, |&i| {
        let n = running.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(n, Ordering::SeqCst);
        if i < 4 {
            barrier.wait();
        }
        calls[i].fetch_add(1, Ordering::SeqCst);
        running.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    })
    .unwrap();
    assert_eq!(peak.into_inner(), 4);
    assert!(calls.into_iter().all(|n| n.into_inner() == 1));
}
#[test]
fn dispatch_stops_on_storage_error() {
    let calls = std::sync::atomic::AtomicUsize::new(0);
    assert!(dispatch(&[1, 2], 1, |_| {
        calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Err("storage".into())
    })
    .is_err());
    assert_eq!(calls.into_inner(), 1);
}

#[test]
fn catalog_defaults_are_executable() {
    let catalog: Value = serde_json::from_str(include_str!("../scenarios.json")).unwrap();
    let mut ids = std::collections::BTreeSet::new();
    for s in catalog["scenarios"].as_array().unwrap() {
        assert!(ids.insert(s["id"].as_str().unwrap()));
        let params: serde_json::Map<String, Value> = s["parameters"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, f)| (k.clone(), f["default"].clone()))
            .collect();
        validate(&json!({"scenario":s["id"],"version":s["version"],"params":params,"bindings":{"A":"7"}})).unwrap();
    }
    assert_eq!(ids.len(), 7);
}
#[test]
fn reject_unsupported_requests_before_usb() {
    for req in [
        json!({"op":"window"}),
        json!({"op":"plan","scenario":"unknown"}),
        json!({"op":"plan","scenario":"phone_geo_setup","version":"1.0.0","params":{"region":"US","check_network":"true"},"bindings":{"a":"1"}}),
    ] {
        assert!(handle(&req).is_err());
    }
}

#[test]
fn managed_recovery_keeps_live_waiters_and_interrupts_dead_workers() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("runs.sqlite3");
    let db = Journal::open(&path).unwrap();
    let req = json!({"scenario":"readiness","version":"1.0.0","params":{"min_battery":20},"bindings":{"a":"1"}});
    let owner = WorkerLease::new(&path, "rust-1-1").unwrap();
    db.enqueue("rust-1-1", &req).unwrap();
    assert!(wait_turn(&path, &db, "rust-1-1", || true).unwrap());
    let waiter = WorkerLease::new(&path, "rust-2-2").unwrap();
    db.enqueue("rust-2-2", &req).unwrap();
    resume(&path).unwrap();
    assert_eq!(db.status("rust-1-1").unwrap(), "running");
    assert_eq!(db.status("rust-2-2").unwrap(), "queued");
    drop(owner);
    assert!(wait_turn(&path, &db, "rust-2-2", || true).unwrap());
    assert_eq!(db.status("rust-1-1").unwrap(), "failed");
    drop(waiter);
    db.enqueue("rust-3-3", &req).unwrap();
    assert!(resume(&path).unwrap().is_none());
    assert_eq!(db.status("rust-3-3").unwrap(), "failed");
    assert!(db.managed_runs().unwrap().is_empty());
    assert!(lease_path(&path, "rust-../../bad").is_err());
}
#[test]
fn queued_device_change_exits_without_dispatch() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("runs.sqlite3");
    let db = Journal::open(&path).unwrap();
    let req = json!({"scenario":"readiness","params":{},"bindings":{"a":"1"}});
    let _lease = WorkerLease::new(&path, "rust-5-3").unwrap();
    db.enqueue("rust-5-3", &req).unwrap();
    assert!(!wait_turn(&path, &db, "rust-5-3", || false).unwrap());
    assert_eq!(db.status("rust-5-3").unwrap(), "failed");
}

#[test]
fn process_death_releases_only_the_interrupted_reservation() {
    const CHILD: &str = "DROIDHUB_TEST_QUEUE_CHILD_DIR";
    let req = json!({"scenario":"readiness","params":{},"bindings":{"A":"1","B":"2"}});
    if let Some(dir) = std::env::var_os(CHILD) {
        let dir = PathBuf::from(dir);
        let path = dir.join("runs.sqlite3");
        let db = Journal::open(&path).unwrap();
        let _lease = WorkerLease::new(&path, "rust-900-1").unwrap();
        db.enqueue("rust-900-1", &req).unwrap();
        assert!(wait_turn(&path, &db, "rust-900-1", || true).unwrap());
        db.record("rust-900-1", "A", &json!({"status":"succeeded"}))
            .unwrap();
        std::fs::write(dir.join("ready"), b"ok").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(12));
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("runs.sqlite3");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "runner::process_death_releases_only_the_interrupted_reservation",
        ])
        .env(CHILD, tmp.path())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(6);
    while !tmp.path().join("ready").exists() {
        if std::time::Instant::now() >= until || child.try_wait().unwrap().is_some() {
            let _ = child.kill();
            let _ = child.wait();
            panic!("queue fixture failed to start")
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let db = Journal::open(&path).unwrap();
    let _lease = WorkerLease::new(&path, "rust-901-2").unwrap();
    db.enqueue("rust-901-2", &req).unwrap();
    resume(&path).unwrap();
    assert!(!db.admit("rust-901-2").unwrap());
    child.kill().unwrap();
    child.wait().unwrap();
    resume(&path).unwrap();
    assert_eq!(db.status("rust-900-1").unwrap(), "partial");
    assert_eq!(db.status("rust-901-2").unwrap(), "queued");
    assert!(db.admit("rust-901-2").unwrap());
}

// A low battery verdict does not imply loss of the USB transport. As in
// the desktop runner, only reach the optional control step after all probes.
fn control_allowed(result: &Value) -> bool {
    matches!(result["status"].as_str(), Some("succeeded" | "failed"))
        && result["steps"]
            .as_array()
            .and_then(|v| v.last())
            .is_some_and(|last| {
                last["id"] == "hardware"
                    && !matches!(
                        last["code"].as_str(),
                        Some("USB_SESSION_CHANGED" | "USB_DISCONNECTED" | "ADB_UNAUTHORIZED")
                    )
            })
}

fn merge_control(result: &mut Value, mut control: Value) {
    let replace = result["status"] != "failed"
        || control["status"] == "cancelled"
        || control["safe_retry"] == false;
    if control["status"] == "succeeded" {
        result["last_ok_step"] = control["step"].clone();
    }
    if replace {
        for key in ["status", "step", "code", "safe_retry"] {
            result[key] = control[key].take();
        }
    }
    if let (Some(steps), Some(additional)) = (
        result["steps"].as_array_mut(),
        control["steps"].as_array_mut(),
    ) {
        steps.append(additional);
    }
}

#[cfg(all(test, not(windows)))]
pub(crate) fn settings_target(
    device: &Device<'_>,
    serial: &str,
    session: &Session,
    dir: &Path,
    embedded: bool,
    cancelled: impl Fn() -> bool,
) -> Value {
    settings_with_progress(
        device,
        serial,
        session,
        dir,
        embedded,
        cancelled,
        |_| Ok(()),
    )
    .unwrap()
}

fn settings_with_progress(
    device: &Device<'_>,
    serial: &str,
    session: &Session,
    dir: &Path,
    embedded: bool,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(&[Value]) -> std::result::Result<(), String>,
) -> std::result::Result<Value, String> {
    let mut recorded = 0;
    let mut legacy_pending = false;
    let mut lease = None;
    let mut intent = None;
    let result = crate::settings_check::run(
        serial,
        embedded,
        |action| match action {
            "transport" => {
                session.check()?;
                device.read("transport", &Value::Null)?;
                session.check()
            }
            "claim" => {
                let (owner, pending) = crate::input::claim_settings(dir, serial)?;
                lease = Some(owner);
                intent = pending;
                if intent.is_none() {
                    legacy_pending = crate::journal::unsettled_settings(
                        dir.parent().ok_or("INPUT_JOURNAL_FAILED")?,
                        serial,
                    )
                    .map_err(|_| "INPUT_JOURNAL_FAILED")?;
                }
                if intent.is_some() || legacy_pending {
                    Err("PENDING_SETTINGS")
                } else {
                    Ok(())
                }
            }
            "screen" => {
                session.check()?;
                let power = device.read("power", &Value::Null)?;
                session.check()?;
                if String::from_utf8_lossy(&power)
                    .lines()
                    .any(|s| s.trim() == "mWakefulness=Awake")
                {
                    Ok(())
                } else {
                    Err("SCREEN_ASLEEP")
                }
            }
            "intent" => {
                session.check()?;
                let owner = lease.as_ref().ok_or("INPUT_JOURNAL_FAILED")?;
                let id = owner
                    .begin("open_settings")
                    .map_err(|_| "INPUT_JOURNAL_FAILED")?;
                let prefix = [
                    json!({"id":"transport","status":"succeeded"}),
                    json!({"id":"settings_screen","status":"succeeded"}),
                    json!({"id":"settings_intent","status":"succeeded"}),
                ];
                let prefix = &prefix[usize::from(embedded)..];
                if progress(prefix).is_err() {
                    let _ = owner.finish(&id, "not_sent");
                    return Err("INPUT_JOURNAL_FAILED");
                }
                recorded = prefix.len();
                intent = Some(id);
                Ok(())
            }
            "open" | "reconcile" => {
                if legacy_pending && action == "reconcile" {
                    return device.settings_visible(session);
                }
                let id = intent.as_deref().ok_or("INPUT_JOURNAL_FAILED")?;
                let owner = lease.as_ref().ok_or("INPUT_JOURNAL_FAILED")?;
                if action == "open" {
                    device.execute(
                        "exec:am start -W -a android.settings.SETTINGS -p com.android.settings",
                        false,
                        Some(session),
                    )?;
                }
                device.settings_visible(session)?;
                owner
                    .finish(
                        id,
                        if action == "open" {
                            "confirmed"
                        } else {
                            "reconciled"
                        },
                    )
                    .map_err(|_| "INPUT_OUTCOME_UNKNOWN")
            }
            _ => Err("PROBE_FAILED"),
        },
        cancelled,
    );
    let steps = result["steps"].as_array().ok_or("Нет этапов проверки")?;
    progress(steps.get(recorded..).ok_or("Неверный порядок этапов")?)?;
    Ok(result)
}

#[test]
fn embedded_control_keeps_diagnostics_and_marks_unknown_input() {
    let mut result = json!({"status":"succeeded","battery":75,"step":"hardware","last_ok_step":"hardware","safe_retry":true,"steps":[{"id":"hardware","status":"succeeded"}]});
    let control = json!({"status":"failed","step":"settings_open","safe_retry":false,"code":"INPUT_OUTCOME_UNKNOWN","steps":[{"id":"settings_open","status":"failed","code":"INPUT_OUTCOME_UNKNOWN"}]});
    merge_control(&mut result, control);
    assert_eq!(result["last_ok_step"], "hardware");
    assert_eq!(result["steps"].as_array().unwrap().len(), 2);
    assert_eq!(result["battery"], 75);
    assert_eq!(result["safe_retry"], false);
    assert_eq!(result["code"], "INPUT_OUTCOME_UNKNOWN");
}

#[test]
fn control_respects_transport_and_preserves_prior_failure() {
    let original = json!({"status":"failed","code":"BATTERY_LOW","step":"check_threshold","safe_retry":true,"steps":[{"id":"hardware","status":"skipped"}]});
    assert!(control_allowed(&original));
    let mut completed = original.clone();
    merge_control(
        &mut completed,
        json!({"status":"succeeded","step":"settings_open","safe_retry":true,"steps":[]}),
    );
    assert_eq!(completed["code"], "BATTERY_LOW");
    assert_eq!(completed["last_ok_step"], "settings_open");
    let mut failed = original.clone();
    merge_control(
        &mut failed,
        json!({"status":"failed","step":"settings_open","code":"INPUT_OUTCOME_UNKNOWN","safe_retry":false,"steps":[]}),
    );
    assert_eq!(failed["code"], "INPUT_OUTCOME_UNKNOWN");
    let mut lost = original;
    lost["steps"][0]["code"] = json!("USB_DISCONNECTED");
    assert!(!control_allowed(&lost));
    lost["steps"][0] = json!({"id":"boot"});
    assert!(!control_allowed(&lost));
}

#[test]
fn scope_change_requires_new_confirmation() {
    let mut req = json!({"scenario":"readiness","version":"1.0.0","params":{"min_battery":20},"bindings":{"A":"1"}});
    let old = identity(&req);
    req["excluded"] = json!({"B":"Нет связи"});
    assert!(validate(&req).is_ok());
    assert_ne!(old, identity(&req));
    for bad in [
        json!({"A":"Нет связи"}),
        json!({"B":"private"}),
        json!({"B":false}),
        json!([]),
    ] {
        req["excluded"] = bad;
        assert!(validate(&req).is_err());
    }
}
