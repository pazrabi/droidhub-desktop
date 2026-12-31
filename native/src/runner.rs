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
        Some("google_warmup") => {
            let account_ok = p["account_entry_id"].as_str().is_some_and(|s| {
                s.is_empty()
                    || (s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            });
            let region_ok = p["region"]
                .as_str()
                .is_some_and(|r| crate::google_warmup::region_profile(r).is_some());
            let days_ok = p["target_days"]
                .as_u64()
                .is_some_and(|d| (1..=365).contains(&d));
            let auth_ok = matches!(
                p["auth_route"].as_str(),
                Some("android_settings" | "browser")
            );
            let mode_ok = matches!(p["run_mode"].as_str(), Some("continuous" | "hybrid"));
            account_ok
                && region_ok
                && days_ok
                && auth_ok
                && mode_ok
                && p["strict_env"].is_boolean()
                && p["force_session"].is_boolean()
                && p["tg_notify"].is_boolean()
        }
        Some("google_region_check") => {
            let account_ok = p["account_entry_id"].as_str().is_some_and(|s| {
                s.is_empty()
                    || (s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            });
            let region_ok = p["region"]
                .as_str()
                .is_some_and(|r| crate::google_warmup::region_profile(r).is_some());
            account_ok
                && region_ok
                && p["submit_appeal"].is_boolean()
                && p["tg_notify"].is_boolean()
        }
        Some("instagram_warmup") => {
            let account_ok = p["account_entry_id"].as_str().is_some_and(|s| {
                s.is_empty()
                    || (s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            });
            let region_ok = p["region"]
                .as_str()
                .is_some_and(|r| crate::google_warmup::region_profile(r).is_some());
            let days_ok = p["target_days"]
                .as_u64()
                .is_some_and(|d| (1..=365).contains(&d));
            let mode_ok = matches!(p["run_mode"].as_str(), Some("continuous" | "hybrid"));
            account_ok
                && region_ok
                && days_ok
                && mode_ok
                && p["force_session"].is_boolean()
                && p["tg_notify"].is_boolean()
        }
        Some("account_warmup") => {
            let account_ok = p["account_entry_id"].as_str().is_some_and(|s| {
                s.is_empty()
                    || (s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            });
            let platform_ok = p["platform"]
                .as_str()
                .is_some_and(crate::account_warmup::valid_platform);
            let cycles_ok = p["duration_cycles"]
                .as_u64()
                .is_some_and(|c| (1..=100).contains(&c));
            let country_ok = p["required_country"]
                .as_str()
                .is_some_and(crate::account_warmup::valid_required_country);
            account_ok && platform_ok && cycles_ok && country_ok
        }
        _ => false,
    };
    let (version, count) = match req["scenario"].as_str() {
        Some("phone_diagnostics" | "settings_check") => ("1.0.0", 0),
        Some("full_diagnostics") => ("1.1.0", 2),
        Some("phone_geo_setup") => ("1.0.0", 1 + usize::from(p.get("check_network").is_some())),
        Some("google_warmup") => ("1.3.0", 8),
        Some("instagram_warmup") => ("1.0.0", 6),
        Some("google_region_check") => ("1.0.0", 4),
        Some("account_warmup") => ("1.2.0", 4),
        _ => ("1.0.0", 1),
    };
    if !valid || req["version"] != version || p.as_object().is_none_or(|m| m.len() != count) {
        return Err("Проверьте параметры и версию сценария".into());
    }
    let devices = req["bindings"].as_object().ok_or("Нет устройств")?;
    if devices.is_empty() {
        return Err("Выберите устройство".into());
    }
    if matches!(
        req["scenario"].as_str(),
        Some("google_warmup" | "google_region_check" | "instagram_warmup" | "account_warmup")
    ) && devices.len() != 1
    {
        return Err("Для этого сценария выберите только одно устройство".into());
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
            Some(
                "settings_check"
                    | "phone_geo_setup"
                    | "google_warmup"
                    | "google_region_check"
                    | "instagram_warmup"
                    | "account_warmup"
            )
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
            } else if name == "google_warmup" {
                let lease = match crate::input::claim(&path.with_file_name("device-input"), serial)
                {
                    Ok(lease) => lease,
                    Err(_) => {
                        let fail_step = json!({
                            "id": "transport",
                            "status": "failed",
                            "code": "INPUT_BUSY_OR_PENDING"
                        });
                        progress(std::slice::from_ref(&fail_step))?;
                        return db
                            .lock()
                            .map_err(|_| "Журнал недоступен")?
                            .record(
                                &id,
                                serial,
                                &json!({
                                    "device_id": serial,
                                    "route": "usb",
                                    "status": "failed",
                                    "step": "transport",
                                    "code": "INPUT_BUSY_OR_PENDING",
                                    "safe_retry": false,
                                    "steps": [fail_step],
                                }),
                            )
                            .map_err(|e| e.to_string().into());
                    }
                };
                let w_dev = AdbWarmupDevice {
                    serial,
                    device,
                    session: &session,
                    lease,
                    net_db: path.with_file_name("network-module.sqlite3"),
                    stop: &stop,
                };
                let w_env = RuntimeWarmupEnv {
                    vault_path: path.with_file_name("vault.dhv"),
                    tg_notify: params["tg_notify"] == true,
                };
                let options = crate::google_warmup::WarmupOptions {
                    account_entry_id: params["account_entry_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    region: params["region"].as_str().unwrap_or("US").to_owned(),
                    target_days: params["target_days"].as_u64().unwrap_or(7).clamp(1, 365) as u32,
                    session_minutes: None,
                    auth_route: params["auth_route"]
                        .as_str()
                        .unwrap_or("android_settings")
                        .to_owned(),
                    strict_env: params["strict_env"] != false,
                    force_session: params["force_session"] == true,
                    tg_notify: params["tg_notify"] != false,
                    human_checkpoint_timeout_secs: None,
                    run_mode: params["run_mode"]
                        .as_str()
                        .unwrap_or("continuous")
                        .to_owned(),
                };
                let plan_store = crate::google_warmup_store::PlanStore::new(
                    path.with_file_name("google_warmup_plans.json"),
                );
                let failed = std::cell::Cell::new(false);
                let mut error = None;
                let mut notify = |step: &Value| {
                    if let Err(e) = progress(std::slice::from_ref(step)) {
                        failed.set(true);
                        error = Some(e);
                    }
                };
                let result = crate::google_warmup::run(
                    serial,
                    &options,
                    &w_dev,
                    &w_env,
                    &plan_store,
                    &stop,
                    &mut notify,
                );
                if let Some(e) = error {
                    return Err(e.into());
                }
                result
            } else if name == "google_region_check" {
                let lease = match crate::input::claim(&path.with_file_name("device-input"), serial)
                {
                    Ok(lease) => lease,
                    Err(_) => {
                        let fail_step = json!({
                            "id": "transport",
                            "status": "failed",
                            "code": "INPUT_BUSY_OR_PENDING"
                        });
                        progress(std::slice::from_ref(&fail_step))?;
                        return db
                            .lock()
                            .map_err(|_| "Журнал недоступен")?
                            .record(
                                &id,
                                serial,
                                &json!({
                                    "device_id": serial,
                                    "route": "usb",
                                    "status": "failed",
                                    "step": "transport",
                                    "code": "INPUT_BUSY_OR_PENDING",
                                    "safe_retry": false,
                                    "steps": [fail_step],
                                }),
                            )
                            .map_err(|e| e.to_string().into());
                    }
                };
                let w_dev = AdbWarmupDevice {
                    serial,
                    device,
                    session: &session,
                    lease,
                    net_db: path.with_file_name("network-module.sqlite3"),
                    stop: &stop,
                };
                let w_env = RuntimeWarmupEnv {
                    vault_path: path.with_file_name("vault.dhv"),
                    tg_notify: params["tg_notify"] == true,
                };
                let options = crate::google_warmup::WarmupOptions {
                    account_entry_id: params["account_entry_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    region: params["region"].as_str().unwrap_or("DE").to_owned(),
                    target_days: 1,
                    session_minutes: None,
                    auth_route: "android_settings".to_owned(),
                    strict_env: false,
                    force_session: true,
                    tg_notify: params["tg_notify"] != false,
                    human_checkpoint_timeout_secs: None,
                    run_mode: "hybrid".to_owned(),
                };
                let plan_store = crate::google_warmup_store::PlanStore::new(
                    path.with_file_name("google_warmup_plans.json"),
                );
                let mut error = None;
                let mut notify = |step: &Value| {
                    if let Err(e) = progress(std::slice::from_ref(step)) {
                        error = Some(e);
                    }
                };
                let result = crate::google_warmup::run_region_check(
                    serial,
                    &options,
                    params["submit_appeal"] == true,
                    &w_dev,
                    &w_env,
                    &plan_store,
                    &stop,
                    &mut notify,
                );
                if let Some(e) = error {
                    return Err(e.into());
                }
                result
            } else if name == "instagram_warmup" {
                let lease = match crate::input::claim(&path.with_file_name("device-input"), serial)
                {
                    Ok(lease) => lease,
                    Err(_) => {
                        let fail_step = json!({
                            "id": "transport",
                            "status": "failed",
                            "code": "INPUT_BUSY_OR_PENDING"
                        });
                        progress(std::slice::from_ref(&fail_step))?;
                        return db
                            .lock()
                            .map_err(|_| "Журнал недоступен")?
                            .record(
                                &id,
                                serial,
                                &json!({
                                    "device_id": serial,
                                    "route": "usb",
                                    "status": "failed",
                                    "step": "transport",
                                    "code": "INPUT_BUSY_OR_PENDING",
                                    "safe_retry": false,
                                    "steps": [fail_step],
                                }),
                            )
                            .map_err(|e| e.to_string().into());
                    }
                };
                let w_dev = AdbWarmupDevice {
                    serial,
                    device,
                    session: &session,
                    lease,
                    net_db: path.with_file_name("network-module.sqlite3"),
                    stop: &stop,
                };
                let w_env = RuntimeWarmupEnv {
                    vault_path: path.with_file_name("vault.dhv"),
                    tg_notify: params["tg_notify"] != false,
                };
                let options = crate::instagram_warmup::IgWarmupOptions {
                    account_entry_id: params["account_entry_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    region: params["region"].as_str().unwrap_or("DE").to_owned(),
                    target_days: params["target_days"].as_u64().unwrap_or(7).clamp(1, 365) as u32,
                    wave_minutes: None,
                    run_mode: params["run_mode"]
                        .as_str()
                        .unwrap_or("continuous")
                        .to_owned(),
                    force_session: params["force_session"] == true,
                    tg_notify: params["tg_notify"] != false,
                };
                let plan_store = crate::google_warmup_store::PlanStore::new(
                    path.with_file_name("instagram_warmup_plans.json"),
                );
                let mut error = None;
                let mut notify = |step: &Value| {
                    if let Err(e) = progress(std::slice::from_ref(step)) {
                        error = Some(e);
                    }
                };
                let result = crate::instagram_warmup::run(
                    serial,
                    &options,
                    &w_dev,
                    &w_env,
                    &plan_store,
                    &stop,
                    &mut notify,
                );
                if let Some(e) = error {
                    return Err(e.into());
                }
                result
            } else if name == "account_warmup" {
                let lease = match crate::input::claim(&path.with_file_name("device-input"), serial)
                {
                    Ok(lease) => lease,
                    Err(_) => {
                        let fail_step = json!({
                            "id": "transport",
                            "status": "failed",
                            "code": "INPUT_BUSY_OR_PENDING"
                        });
                        progress(std::slice::from_ref(&fail_step))?;
                        return db
                            .lock()
                            .map_err(|_| "Журнал недоступен")?
                            .record(
                                &id,
                                serial,
                                &json!({
                                    "device_id": serial,
                                    "route": "usb",
                                    "status": "failed",
                                    "step": "transport",
                                    "code": "INPUT_BUSY_OR_PENDING",
                                    "safe_retry": false,
                                    "steps": [fail_step],
                                }),
                            )
                            .map_err(|e| e.to_string().into());
                    }
                };
                let w_dev = AdbWarmupDevice {
                    serial,
                    device,
                    session: &session,
                    lease,
                    net_db: path.with_file_name("network-module.sqlite3"),
                    stop: &stop,
                };
                let w_env = RuntimeWarmupEnv {
                    vault_path: path.with_file_name("vault.dhv"),
                    tg_notify: false,
                };
                let options = crate::account_warmup::AccountWarmupOptions {
                    account_entry_id: params["account_entry_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    platform: params["platform"].as_str().unwrap_or("browser").to_owned(),
                    duration_cycles: params["duration_cycles"]
                        .as_u64()
                        .unwrap_or(5)
                        .clamp(1, 100) as u32,
                    required_country: params["required_country"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                };
                let failed = std::cell::Cell::new(false);
                let mut error = None;
                let mut notify = |step: &Value| {
                    if let Err(e) = progress(std::slice::from_ref(step)) {
                        failed.set(true);
                        error = Some(e);
                    }
                };
                let result = crate::account_warmup::run(
                    serial,
                    &options,
                    &w_dev,
                    &w_env,
                    &stop,
                    &mut notify,
                );
                if let Some(e) = error {
                    return Err(e.into());
                }
                result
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
                let mut result = if matches!(name, "phone_diagnostics" | "full_diagnostics") {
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
                if name == "full_diagnostics" && !stop() {
                    run_extra_full_diagnostics(
                        &mut result,
                        serial,
                        &path.with_file_name("device-input"),
                        &probe,
                        &mut notify,
                    );
                }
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

struct AdbWarmupDevice<'a> {
    serial: &'a str,
    device: &'a Device<'a>,
    session: &'a Session,
    lease: crate::input::Lease,
    net_db: PathBuf,
    stop: &'a dyn Fn() -> bool,
}

impl crate::google_warmup::WarmupDevice for AdbWarmupDevice<'_> {
    fn check_transport(&self) -> std::result::Result<(), &'static str> {
        if (self.stop)() {
            return Err("CANCELLED");
        }
        self.session.check()?;
        self.device.check_transport()
    }

    fn shell(&self, cmd: &str, timeout_secs: u64) -> std::result::Result<String, &'static str> {
        if (self.stop)() {
            return Err("CANCELLED");
        }
        self.session.check()?;
        let out = self
            .device
            .shell_timeout(cmd, timeout_secs, Some(self.session))?;
        self.session.check()?;
        if (self.stop)() {
            return Err("CANCELLED");
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn write_env(&self, cmd: &str, action: &str) -> std::result::Result<(), &'static str> {
        if (self.stop)() {
            return Err("CANCELLED");
        }
        self.device
            .leased_shell(action, cmd, 8, &self.lease, self.session)
    }

    fn input_tap(&self, x: u32, y: u32) -> std::result::Result<(), &'static str> {
        if (self.stop)() {
            return Err("CANCELLED");
        }
        self.device.leased_shell(
            "input_tap",
            &format!("input tap {x} {y}"),
            12,
            &self.lease,
            self.session,
        )
    }

    fn input_swipe(
        &self,
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        duration_ms: u32,
    ) -> std::result::Result<(), &'static str> {
        if (self.stop)() {
            return Err("CANCELLED");
        }
        let dur = duration_ms.clamp(50, 5000);
        self.device.leased_shell(
            "input_swipe",
            &format!("input swipe {x1} {y1} {x2} {y2} {dur}"),
            12,
            &self.lease,
            self.session,
        )
    }

    fn input_key(&self, key: u32) -> std::result::Result<(), &'static str> {
        if (self.stop)() {
            return Err("CANCELLED");
        }
        self.device.leased_shell(
            "input_key",
            &format!("input keyevent {key}"),
            12,
            &self.lease,
            self.session,
        )
    }

    fn input_text(&self, text: &str) -> std::result::Result<(), &'static str> {
        if (self.stop)() {
            return Err("CANCELLED");
        }
        if text.is_empty() {
            return Ok(());
        }
        let encoded = zeroize::Zeroizing::new(text.replace(' ', "%s"));
        let timeout = (5.0 + text.chars().count() as f64 * 0.45).max(12.0).ceil() as u64;
        let cmd = zeroize::Zeroizing::new(format!("input text {}", Device::shell_quote(&encoded)));
        self.device
            .leased_shell("input_text", &cmd, timeout, &self.lease, self.session)
    }

    fn launch_app(&self, package: &str) -> std::result::Result<(), &'static str> {
        if (self.stop)() {
            return Err("CANCELLED");
        }
        if !valid_package(package) {
            return Err("PROBE_FAILED");
        }
        let cmd = launch_app_command(package);
        self.device.leased_shell_app(
            "launch_app",
            &cmd,
            20,
            Some(package),
            &self.lease,
            self.session,
        )
    }

    fn open_url(&self, url: &str, package: Option<&str>) -> std::result::Result<(), &'static str> {
        if (self.stop)() {
            return Err("CANCELLED");
        }
        if url.is_empty() || url.chars().any(char::is_control) {
            return Err("PROBE_FAILED");
        }
        let pkg_flag = match package {
            Some(pkg) if !pkg.is_empty() => {
                if !valid_package(pkg) {
                    return Err("PROBE_FAILED");
                }
                format!(" -p {pkg}")
            }
            _ => String::new(),
        };
        let cmd = format!(
            "am start -a android.intent.action.VIEW -d {}{}",
            Device::shell_quote(url),
            pkg_flag
        );
        self.device
            .leased_shell_app("open_url", &cmd, 15, package, &self.lease, self.session)
    }

    fn package_installed(&self, package: &str) -> std::result::Result<bool, &'static str> {
        if (self.stop)() {
            return Err("CANCELLED");
        }
        if !valid_package(package) {
            return Err("PROBE_FAILED");
        }
        self.session.check()?;
        let out = self.device.shell_timeout(
            &format!("pm list packages {package}"),
            8,
            Some(self.session),
        )?;
        self.session.check()?;
        Ok(String::from_utf8_lossy(&out)
            .lines()
            .any(|line| line.trim().strip_prefix("package:") == Some(package)))
    }

    fn check_network(
        &self,
        region: &str,
        max_age_secs: i64,
    ) -> std::result::Result<(), &'static str> {
        verify_warmup_country(
            &self.net_db,
            self.serial,
            region,
            max_age_secs,
            |step, arg| {
                if (self.stop)() {
                    return Err("CANCELLED");
                }
                self.session.check()?;
                let params = match arg {
                    Some(proxy) => json!({"proxy": proxy}),
                    None => Value::Null,
                };
                let bytes = self
                    .device
                    .read_in_session(step, &params, Some(self.session))?;
                self.session.check()?;
                if (self.stop)() {
                    return Err("CANCELLED");
                }
                Ok(bytes)
            },
        )
    }
}

struct RuntimeWarmupEnv {
    vault_path: PathBuf,
    tg_notify: bool,
}

impl crate::google_warmup::WarmupEnv for RuntimeWarmupEnv {
    fn load_account(
        &self,
        entry_id: &str,
    ) -> std::result::Result<crate::google_warmup::AccountCredentials, &'static str> {
        use zeroize::Zeroize;
        let mut entry =
            crate::vault::get(&self.vault_path, entry_id).map_err(|_| "ACCOUNT_NOT_ASSIGNED")?;
        let folder_ok = matches!(
            entry["folder"].as_str(),
            Some("youtube" | "tiktok" | "instagram" | "google")
        );
        let login = zeroize::Zeroizing::new(
            entry["login"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_owned(),
        );
        let password =
            zeroize::Zeroizing::new(entry["password"].as_str().unwrap_or_default().to_owned());
        let notes = zeroize::Zeroizing::new(entry["notes"].as_str().unwrap_or_default().to_owned());
        if let Some(obj) = entry.as_object_mut() {
            for key in ["login", "password", "notes"] {
                if let Some(Value::String(s)) = obj.get_mut(key) {
                    s.zeroize();
                }
            }
        }
        if !folder_ok || login.is_empty() {
            return Err("ACCOUNT_NOT_ASSIGNED");
        }
        let totp_secret = crate::warmup_helpers::extract_totp_secret(&notes);
        Ok(crate::google_warmup::AccountCredentials {
            login,
            password,
            totp_secret,
        })
    }

    fn notify(&self, message: &str) {
        crate::telegram::notify_all(message, self.tg_notify);
    }

    fn sleep(&self, seconds: f64, cancelled: &dyn Fn() -> bool) -> bool {
        if seconds <= 0.0 {
            return !cancelled();
        }
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds.max(0.0));
        loop {
            if cancelled() {
                return false;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return true;
            }
            std::thread::sleep((deadline - now).min(std::time::Duration::from_millis(100)));
        }
    }

    fn now_secs(&self) -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    }
}

fn launch_app_command(package: &str) -> String {
    format!(
        "c=$(cmd package resolve-activity --brief -a android.intent.action.MAIN \
         -c android.intent.category.LAUNCHER {package} 2>/dev/null | tail -n 1); \
         case \"$c\" in */*) out=$(am start -n \"$c\" 2>&1); rc=$?; \
         case \"$out\" in *Error*) false ;; *) [ \"$rc\" -eq 0 ] ;; esac ;; \
         *) monkey -p {package} -c android.intent.category.LAUNCHER 1 ;; esac"
    )
}

fn verify_warmup_country(
    db_path: &Path,
    serial: &str,
    region: &str,
    max_age_secs: i64,
    mut read: impl FnMut(&str, Option<&str>) -> std::result::Result<Vec<u8>, &'static str>,
) -> std::result::Result<(), &'static str> {
    use crate::network_profile::{
        external, load, network_id, proxy, valid_endpoint, vpn_owners, V2BOX,
    };
    use crate::phone::{internet_validated, vpn_active};
    use zeroize::Zeroizing;

    const UNKNOWN: &str = "NETWORK_UNVERIFIED";
    let profile = load(db_path, serial).map_err(|_| UNKNOWN)?;

    let net = read("network", None)?;
    let before_id = network_id(&net)
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or("NETWORK_COUNTRY_MISMATCH")?;
    if internet_validated(&net) != Some(true) {
        return Err("NETWORK_COUNTRY_MISMATCH");
    }
    let config = Zeroizing::new(read("proxy_settings", None)?);
    let observed = proxy(&config).map_err(|_| UNKNOWN)?.0;
    let vpn = vpn_active(&net).ok_or(UNKNOWN)?;

    if max_age_secs > 0 && db_path.exists() {
        if let Ok(conn) = rusqlite::Connection::open_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        ) {
            let _ = conn.busy_timeout(std::time::Duration::from_millis(200));
            if let Ok(row) = conn.query_row(
                "SELECT country_code, vpn_active, http_proxy, checked_at, last_error
                   FROM phone_exit_states
                  WHERE serial = ?",
                [serial],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            ) {
                let (cc, cached_vpn, cached_proxy, checked_at, last_error) = row;
                let fresh = chrono::DateTime::parse_from_rfc3339(checked_at.trim())
                    .ok()
                    .is_some_and(|ts| {
                        let age = chrono::Utc::now()
                            .signed_duration_since(ts.with_timezone(&chrono::Utc))
                            .num_seconds();
                        (0..=max_age_secs).contains(&age)
                    });
                let vpn_ok = cached_vpn.is_some_and(|v| (v != 0) == vpn);
                let proxy_ok = match observed.as_deref() {
                    Some(obs) => {
                        !cached_proxy.is_empty() && cached_proxy == obs
                            || profile.mode == "http_proxy" && profile.endpoint.as_str() == obs
                    }
                    None => cached_proxy.is_empty(),
                };
                if fresh && last_error.is_empty() && vpn_ok && proxy_ok {
                    if country_matches(&cc, region) {
                        return Ok(());
                    } else {
                        return Err("NETWORK_COUNTRY_MISMATCH");
                    }
                }
            }
        }
    }

    let raw = if profile.mode == "http_proxy"
        && valid_endpoint(&profile.endpoint)
        && observed.as_deref() == Some(profile.endpoint.as_str())
    {
        Zeroizing::new(read("public_ip_proxy", Some(profile.endpoint.as_str()))?)
    } else if observed.is_some() {
        return Err(UNKNOWN);
    } else {
        match profile.mode.as_str() {
            "" => {}
            "direct" if !vpn => {}
            "vless_cascade" if vpn => {
                let raw_owner = read("vpn_owner", None)?;
                let owners = vpn_owners(std::str::from_utf8(&raw_owner).ok());
                if owners.len() != 1 || !owners.contains(V2BOX) {
                    return Err(UNKNOWN);
                }
            }
            "vless_cascade" => return Err("VPN_OFF"),
            _ => return Err(UNKNOWN),
        }
        Zeroizing::new(read("public_ip", None)?)
    };

    let exit = external(&raw).map_err(|_| "IP_PROBE_EMPTY")?;
    let net_after = read("network", None)?;
    let after_id = network_id(&net_after)
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or(UNKNOWN)?;
    let config_after = Zeroizing::new(read("proxy_settings", None)?);
    if after_id != before_id
        || vpn_active(&net_after) != Some(vpn)
        || config_after.as_slice() != config.as_slice()
        || load(db_path, serial).map_err(|_| UNKNOWN)? != profile
    {
        return Err(UNKNOWN);
    }
    if country_matches(&exit.cc, region) {
        if db_path.exists() {
            if let Ok(conn) = rusqlite::Connection::open(db_path) {
                let _ = conn.busy_timeout(std::time::Duration::from_millis(200));
                let now_iso =
                    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                let _ = conn.execute(
                    "UPDATE phone_exit_states
                        SET exit_ip = ?2,
                            country_code = ?3,
                            country_name = ?4,
                            city = ?5,
                            isp = ?6,
                            vpn_active = ?7,
                            http_proxy = ?8,
                            probe_method = ?9,
                            checked_at = ?10,
                            last_error = ''
                      WHERE serial = ?1",
                    rusqlite::params![
                        serial,
                        exit.ip.to_string(),
                        exit.cc,
                        exit.country_name,
                        exit.city,
                        exit.isp,
                        i64::from(vpn),
                        observed.as_deref().unwrap_or(""),
                        format!("warmup:{}", exit.source),
                        now_iso,
                    ],
                );
            }
        }
        Ok(())
    } else {
        Err("NETWORK_COUNTRY_MISMATCH")
    }
}

fn country_matches(actual: &str, required: &str) -> bool {
    let actual = actual.trim();
    let required = required.trim();
    if required.is_empty() {
        return true;
    }
    if actual.is_empty() {
        return false;
    }
    if required.eq_ignore_ascii_case("ANY_FOREIGN") {
        return !actual.eq_ignore_ascii_case("RU");
    }
    actual.eq_ignore_ascii_case(required)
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
    assert_eq!(ids.len(), 11);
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
fn append_diag_step(
    result: &mut Value,
    notify: &mut dyn FnMut(&Value),
    entry: Value,
    fatal_code: Option<&'static str>,
) {
    let step_id = entry["id"].as_str().unwrap_or_default().to_owned();
    notify(&entry);
    if let Some(steps) = result["steps"].as_array_mut() {
        steps.push(entry);
    }
    if let Some(code) = fatal_code {
        if result["status"] == "succeeded" {
            result["status"] = json!("failed");
            result["step"] = json!(step_id);
            result["code"] = json!(code);
        }
    } else if result["status"] == "succeeded" {
        result["last_ok_step"] = json!(step_id);
    }
}

fn run_extra_full_diagnostics(
    result: &mut Value,
    serial: &str,
    input_dir: &Path,
    probe: &impl Fn(&str) -> std::result::Result<Vec<u8>, &'static str>,
    notify: &mut dyn FnMut(&Value),
) {
    if !control_allowed(result) {
        return;
    }
    // 1. Screen awake & lockscreen check (read-only)
    if let Ok(power_raw) = probe("power") {
        let power = String::from_utf8_lossy(&power_raw);
        let awake = power.lines().any(|l| l.trim() == "mWakefulness=Awake");
        let locked = probe("focus").ok().is_some_and(|raw| {
            let txt = String::from_utf8_lossy(&raw);
            txt.contains("isKeyguardShowing=true")
                || txt.contains("mShowingLockscreen=true")
                || txt.contains("mDreamingLockscreen=true")
        });
        let (status, code, summary) = if !awake {
            ("failed", Some("SCREEN_ASLEEP"), "Экран выключен (спит)")
        } else if locked {
            ("failed", Some("SCREEN_LOCKED"), "Экран заблокирован")
        } else {
            ("succeeded", None, "Экран активен, не заблокирован")
        };
        let mut entry = json!({"id": "screen", "status": status, "summary": summary});
        if let Some(c) = code {
            entry["code"] = json!(c);
        }
        append_diag_step(result, notify, entry, code);
    }

    // 2. Environment (timezone, locale, 12/24h format) — read-only
    if let Ok(env_raw) = probe("env_info") {
        let txt = String::from_utf8_lossy(&env_raw);
        let mut tz = "";
        let mut loc = "";
        let mut rloc = "";
        let mut fmt = "";
        for line in txt.lines() {
            let line = line.trim();
            if let Some(v) = line.strip_prefix("tz=") {
                tz = v.trim();
            } else if let Some(v) = line.strip_prefix("loc=") {
                loc = v.trim();
            } else if let Some(v) = line.strip_prefix("rloc=") {
                rloc = v.trim();
            } else if let Some(v) = line.strip_prefix("fmt=") {
                fmt = v.trim();
            }
        }
        let eff_loc = if !loc.is_empty() { loc } else { rloc };
        let fmt_label = match fmt {
            "24" => "24ч",
            "12" => "12ч",
            _ => "авто",
        };
        let summary = format!(
            "{} · {} · {fmt_label}",
            if tz.is_empty() { "—" } else { tz },
            if eff_loc.is_empty() { "—" } else { eff_loc }
        );
        append_diag_step(
            result,
            notify,
            json!({"id": "env_info", "status": "succeeded", "summary": summary}),
            None,
        );
    }

    // 3. Proxy & private DNS summary (read-only, no addresses leaked)
    if let Ok(proxy_raw) = probe("proxy_settings") {
        let lines: Vec<String> = String::from_utf8_lossy(&proxy_raw)
            .lines()
            .map(|l| l.trim().to_owned())
            .collect();
        let is_set = |i: usize| {
            lines
                .get(i)
                .is_some_and(|v| !matches!(v.as_str(), "" | "null" | ":0"))
        };
        let pac_on = is_set(0);
        let proxy_on = is_set(1) || is_set(2);
        let dns_mode = lines.get(5).map(String::as_str).unwrap_or("—");
        let dns_label = match dns_mode {
            "hostname" => "частный DNS: вручную",
            "opportunistic" => "частный DNS: авто",
            "off" => "частный DNS: выкл.",
            _ => "частный DNS: —",
        };
        let summary = format!(
            "Прокси: {} · PAC: {} · {dns_label}",
            if proxy_on { "вкл." } else { "выкл." },
            if pac_on { "вкл." } else { "выкл." }
        );
        append_diag_step(
            result,
            notify,
            json!({"id": "proxy_detail", "status": "succeeded", "summary": summary}),
            None,
        );
    }

    // 4. USB input queue state (read-only)
    match crate::input::pending(input_dir, serial) {
        Ok(None) => append_diag_step(
            result,
            notify,
            json!({
                "id": "usb_input",
                "status": "succeeded",
                "summary": "Очередь ввода свободна"
            }),
            None,
        ),
        Ok(Some(_)) => append_diag_step(
            result,
            notify,
            json!({
                "id": "usb_input",
                "status": "failed",
                "code": "PENDING_USB_INPUT",
                "summary": "Есть незавершённое действие на телефоне"
            }),
            Some("PENDING_USB_INPUT"),
        ),
        Err(_) => {}
    }

    // 5. Key apps availability (read-only, informational)
    if let Ok(apps_raw) = probe("key_apps") {
        let txt = String::from_utf8_lossy(&apps_raw);
        let installed = |pkg: &str| {
            txt.lines()
                .any(|l| l.trim().strip_prefix("package:") == Some(pkg))
        };
        let list = [
            ("com.android.chrome", "Chrome"),
            ("com.google.android.youtube", "YouTube"),
            ("com.google.android.gm", "Gmail"),
            ("com.android.vending", "Play Store"),
        ];
        let mut present = Vec::new();
        let mut missing = Vec::new();
        for (pkg, label) in list {
            if installed(pkg) {
                present.push(label);
            } else {
                missing.push(label);
            }
        }
        let summary = if missing.is_empty() {
            format!("Все установлены: {}", present.join(", "))
        } else {
            format!(
                "Есть: {} · нет: {}",
                if present.is_empty() {
                    "—".to_owned()
                } else {
                    present.join(", ")
                },
                missing.join(", ")
            )
        };
        append_diag_step(
            result,
            notify,
            json!({"id": "key_apps", "status": "succeeded", "summary": summary}),
            None,
        );
    }
}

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

#[test]
fn google_warmup_validation_and_network_verify_work() {
    let valid_req = json!({
        "scenario": "google_warmup",
        "version": "1.3.0",
        "params": {
            "run_mode": "continuous",
            "account_entry_id": "0123456789abcdef0123456789abcdef",
            "region": "DE",
            "target_days": 14,
            "auth_route": "browser",
            "strict_env": true,
            "force_session": false,
            "tg_notify": true
        },
        "bindings": {"A": "7"}
    });
    assert!(validate(&valid_req).is_ok());

    let mut hybrid_req = valid_req.clone();
    hybrid_req["params"]["run_mode"] = json!("hybrid");
    assert!(validate(&hybrid_req).is_ok());

    let mut bad_mode = valid_req.clone();
    bad_mode["params"]["run_mode"] = json!("turbo");
    assert!(validate(&bad_mode).is_err());

    let mut two_targets = valid_req.clone();
    two_targets["bindings"] = json!({"A": "7", "B": "8"});
    assert!(validate(&two_targets).is_err());

    let mut bad_account = valid_req.clone();
    bad_account["params"]["account_entry_id"] = json!("not-hex");
    assert!(validate(&bad_account).is_err());

    let mut bad_region = valid_req.clone();
    bad_region["params"]["region"] = json!("ZZ");
    assert!(validate(&bad_region).is_err());

    let mut bad_days = valid_req.clone();
    bad_days["params"]["target_days"] = json!(0);
    assert!(validate(&bad_days).is_err());

    let mut bad_auth = valid_req;
    bad_auth["params"]["auth_route"] = json!("ssh");
    assert!(validate(&bad_auth).is_err());

    let dir = tempfile::tempdir().unwrap();
    let net_db = dir.path().join("network-module.sqlite3");
    let conn = rusqlite::Connection::open(&net_db).unwrap();
    conn.execute_batch(
        "CREATE TABLE phone_exit_states(
            serial TEXT PRIMARY KEY, exit_ip TEXT NOT NULL, country_code TEXT NOT NULL,
            country_name TEXT NOT NULL, city TEXT NOT NULL, isp TEXT NOT NULL,
            vpn_active INTEGER, http_proxy TEXT NOT NULL, private_dns_mode TEXT NOT NULL,
            wifi_ssid TEXT NOT NULL, probe_method TEXT NOT NULL, checked_at TEXT NOT NULL,
            last_error TEXT NOT NULL
        );",
    )
    .unwrap();
    let now_rfc3339 = chrono::Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO phone_exit_states VALUES('A','203.0.113.8','DE','','','',0,'','','','test',?,'')",
        [&now_rfc3339],
    )
    .unwrap();
    drop(conn);

    let net_ok = b"Active default network: 100\nCurrent Networks:\n  NetworkAgentInfo{network{100} nc{Transports: WIFI Capabilities: INTERNET&VALIDATED} lp{DnsAddresses: [ /1.1.1.1 ]}}\nStatus:\n".to_vec();
    let proxy_off = b"null\n:0\nnull\nnull\nnull\nopportunistic\n".to_vec();
    let res = verify_warmup_country(&net_db, "A", "DE", 300, |step, _| match step {
        "network" => Ok(net_ok.clone()),
        "proxy_settings" => Ok(proxy_off.clone()),
        _ => panic!("unexpected live probe when cache is fresh: {step}"),
    });
    assert!(res.is_ok());

    let res_mismatch = verify_warmup_country(&net_db, "A", "US", 300, |step, _| match step {
        "network" => Ok(net_ok.clone()),
        "proxy_settings" => Ok(proxy_off.clone()),
        _ => panic!("unexpected probe"),
    });
    assert_eq!(res_mismatch, Err("NETWORK_COUNTRY_MISMATCH"));

    let res_foreign =
        verify_warmup_country(&net_db, "A", "ANY_FOREIGN", 300, |step, _| match step {
            "network" => Ok(net_ok.clone()),
            "proxy_settings" => Ok(proxy_off.clone()),
            _ => panic!("unexpected probe"),
        });
    assert!(res_foreign.is_ok());
    assert!(!country_matches("RU", "ANY_FOREIGN"));
    assert!(country_matches("DE", "ANY_FOREIGN"));
}

#[test]
fn account_warmup_validation_enforces_single_target_and_params() {
    let valid_req = json!({
        "scenario": "account_warmup",
        "version": "1.2.0",
        "params": {
            "account_entry_id": "0123456789abcdef0123456789abcdef",
            "platform": "youtube",
            "duration_cycles": 5,
            "required_country": "ANY_FOREIGN"
        },
        "bindings": {"A": "7"}
    });
    assert!(validate(&valid_req).is_ok());

    let mut two_targets = valid_req.clone();
    two_targets["bindings"] = json!({"A": "7", "B": "8"});
    assert!(validate(&two_targets).is_err());

    let mut bad_platform = valid_req.clone();
    bad_platform["params"]["platform"] = json!("unknown_app");
    assert!(validate(&bad_platform).is_err());

    let mut bad_cycles = valid_req.clone();
    bad_cycles["params"]["duration_cycles"] = json!(101);
    assert!(validate(&bad_cycles).is_err());

    let mut bad_country = valid_req;
    bad_country["params"]["required_country"] = json!("germany");
    assert!(validate(&bad_country).is_err());
}

#[test]
fn launch_app_command_prefers_resolve_activity_with_monkey_fallback() {
    let cmd = launch_app_command("com.google.android.youtube");
    assert!(cmd.contains("cmd package resolve-activity"));
    assert!(cmd.contains("am start -n"));
    assert!(cmd.contains("monkey -p com.google.android.youtube"));
}

#[test]
fn extra_full_diagnostics_checks_screen_env_proxy_input_and_apps() {
    let dir = tempfile::tempdir().unwrap();
    let input_dir = dir.path().join("device-input");
    let mut result = json!({
        "status": "succeeded",
        "step": "hardware",
        "last_ok_step": "hardware",
        "code": null,
        "safe_retry": true,
        "steps": [{"id": "hardware", "status": "succeeded"}]
    });
    let mut events = Vec::new();
    run_extra_full_diagnostics(
        &mut result,
        "DEV1",
        &input_dir,
        &|step| match step {
            "power" => Ok(b"mWakefulness=Awake\n".to_vec()),
            "focus" => Ok(b"isKeyguardShowing=true\n".to_vec()),
            "env_info" => Ok(b"tz=Europe/Berlin\nloc=de-DE\nrloc=en-US\nfmt=24\n".to_vec()),
            "proxy_settings" => Ok(b"null\n:0\nnull\nnull\nnull\nopportunistic\n".to_vec()),
            "key_apps" => {
                Ok(b"package:com.android.chrome\npackage:com.google.android.youtube\n".to_vec())
            }
            _ => Err("PROBE_FAILED"),
        },
        &mut |e| events.push(e.clone()),
    );
    assert_eq!(result["status"], "failed");
    assert_eq!(result["code"], "SCREEN_LOCKED");
    assert_eq!(result["step"], "screen");
    let ids: Vec<&str> = events.iter().filter_map(|e| e["id"].as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "screen",
            "env_info",
            "proxy_detail",
            "usb_input",
            "key_apps"
        ]
    );
    assert!(events[1]["summary"]
        .as_str()
        .unwrap()
        .contains("Europe/Berlin"));
    assert!(events[2]["summary"]
        .as_str()
        .unwrap()
        .contains("частный DNS: авто"));
    assert!(events[3]["status"] == "succeeded");
    assert!(events[4]["summary"].as_str().unwrap().contains("Chrome"));
    assert!(events[4]["summary"].as_str().unwrap().contains("Gmail"));
}

#[test]
fn phone_diagnostics_flags_low_storage_and_memory() {
    let value = crate::phone::run(
        "full_diagnostics",
        "DEV1",
        &json!({"min_battery": 10}),
        |step| {
            match step {
            "transport" => Ok(vec![]),
            "android_version" => Ok(b"13\n".to_vec()),
            "boot" => Ok(b"1\n".to_vec()),
            "battery" => Ok(b"level: 80\nhealth: 2\ntemperature: 280\nstatus: 3\n".to_vec()),
            "storage" => Ok(b"Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/dm-0 10485760 9961472 524288 95% /data\n".to_vec()),
            "memory" => Ok(b"MemTotal: 2097152 kB\nMemAvailable: 102400 kB\n".to_vec()),
            "network" => Err("PROBE_FAILED"),
            "frame" => Err("INVALID_FRAME"),
            "hardware" => Err("PROBE_FAILED"),
            _ => Err("PROBE_FAILED"),
        }
        },
        || false,
    );
    assert_eq!(value["status"], "failed");
    assert_eq!(value["code"], "STORAGE_LOW");
    let steps = value["steps"].as_array().unwrap();
    let mem = steps.iter().find(|s| s["id"] == "memory").unwrap();
    assert_eq!(mem["code"], "MEMORY_LOW");
}
