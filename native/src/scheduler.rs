//! One local scheduler per profile. Child jobs still use the ordinary queue.
use crate::{
    runner,
    schedule::{Config, Job},
    usb::Session,
    watchdog,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, &'static str>;
const DB: &str = "Ошибка журнала расписаний";
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub fn fingerprint(job: &Job) -> String {
    let identity = json!([job.id, job.serial, job.scenario, job.version, job.params]);
    format!("{:x}", Sha256::digest(identity.to_string().as_bytes()))
}
fn key(job: &str, slot: &str, attempt: u8) -> String {
    format!(
        "schedule-{:x}",
        Sha256::digest(format!("{job}:{slot}:{attempt}").as_bytes())
    )
}

struct State {
    slot: String,
    attempt: u8,
    expires: i64,
    next: i64,
    status: String,
}
impl State {
    fn done(&self) -> bool {
        matches!(
            self.status.as_str(),
            "succeeded" | "failed" | "partial" | "cancelled" | "expired" | "missing"
        )
    }
    fn save(&self, db: &Connection, id: &str) -> Result<()> {
        db.execute(
            "INSERT INTO native_schedule_state(job,slot,attempt,expires,next,status)
             VALUES(?,?,?,?,?,?) ON CONFLICT(job) DO UPDATE SET
                slot=excluded.slot,attempt=excluded.attempt,expires=excluded.expires,
                next=excluded.next,status=excluded.status
             WHERE (slot,attempt,expires,next,status) !=
                (excluded.slot,excluded.attempt,excluded.expires,excluded.next,excluded.status)",
            params![
                id,
                self.slot,
                self.attempt,
                self.expires,
                self.next,
                self.status
            ],
        )
        .map_err(|_| DB)?;
        Ok(())
    }
    fn load(db: &Connection, id: &str) -> Result<Option<Self>> {
        db.query_row(
            "SELECT slot,attempt,expires,next,status FROM native_schedule_state WHERE job=?",
            [id],
            |r| {
                Ok(Self {
                    slot: r.get(0)?,
                    attempt: r.get(1)?,
                    expires: r.get(2)?,
                    next: r.get(3)?,
                    status: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(|_| DB)
    }
}
/// Read the exact current attempt without initializing a schedule or changing the journal.
pub fn active_attempt(db: &Connection, fingerprint: &str) -> Option<String> {
    let state = State::load(db, fingerprint).ok()??;
    if state.done() {
        return None;
    }
    let request = format!("schedule:{}", key(fingerprint, &state.slot, state.attempt));
    db.query_row(
        "SELECT run_id FROM runs WHERE request_id=? AND status IN ('queued','running')",
        [request],
        |r| r.get(0),
    )
    .ok()
}
pub(crate) fn initialize(path: &Path) -> Result<Connection> {
    crate::journal::Journal::open(path).map_err(|_| DB)?;
    let db = Connection::open(path).map_err(|_| DB)?;
    db.busy_timeout(Duration::from_secs(2)).map_err(|_| DB)?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS native_schedule_state(
        job TEXT PRIMARY KEY,slot TEXT NOT NULL,attempt INTEGER NOT NULL,
        expires INTEGER NOT NULL,next INTEGER NOT NULL,status TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS native_schedule_alerts(
        id INTEGER PRIMARY KEY CHECK(id=1),fleet TEXT NOT NULL,state TEXT NOT NULL)",
    )
    .map_err(|_| DB)?;
    Ok(db)
}

struct Tick<'a> {
    db: &'a Connection,
    config: &'a Config,
    at: i64,
}
fn blocks(job: &Job, issue: &Value) -> bool {
    job.requires_network || !watchdog::network_issue(issue)
}

impl Tick<'_> {
    fn describe(
        &self,
        job: &Job,
        index: usize,
        device: usize,
        status: &str,
        issues: &[Value],
    ) -> Result<Value> {
        let mut row = json!({"index":index+1,"status":status,"device_index":device+1,
            "period":job.period(self.at,self.config.zone)});
        if status == "blocked" {
            row["blockers"] =
                Value::Array(issues.iter().filter(|v| blocks(job, v)).cloned().collect());
        }
        if status == "retry" {
            if let Some(state) = State::load(self.db, &fingerprint(job))? {
                row["attempt"] = json!(state.attempt);
                row["retry_limit"] = json!(job.retries);
                row["retry_at"] = json!(state.next);
                row["expires_at"] = json!(state.expires);
            }
        }
        Ok(row)
    }

    fn advance(
        &self,
        job: &Job,
        issues: &[Value],
        submit: impl FnOnce(&str, i64) -> bool,
    ) -> Result<String> {
        let id = fingerprint(job);
        let at = self.at;
        let due = job.slot(
            at,
            self.config.zone,
            180.max(self.config.health.poll_seconds * 2),
        );
        let network = issues.iter().any(watchdog::network_issue);
        let blocked = issues.iter().any(|issue| blocks(job, issue));
        let mut current = State::load(self.db, &id)?;
        if let Some(s) = current.as_mut().filter(|s| !s.done()) {
            let request = key(&id, &s.slot, s.attempt);
            let saved:Option<(String,Option<String>)>=self.db.query_row(
                "SELECT r.status,t.result FROM runs r JOIN run_targets t USING(run_id) WHERE r.request_id=? AND t.device_id=?",
                params![format!("schedule:{request}"),job.serial],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_|DB)?;
            if let Some((status, raw)) = saved {
                s.status = status;
                if matches!(s.status.as_str(), "running" | "queued") {
                    s.save(self.db, &id)?;
                    return Ok(s.status.clone());
                }
                let result = raw
                    .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                    .unwrap_or_default();
                if s.status == "failed"
                    && crate::journal::retry_allowed(&result, &job.serial, "failed")
                    && s.attempt < job.retries
                    && (result["code"] == "RUN_INTERRUPTED"
                        || (job.requires_network && network && result["code"] == "TIMEOUT"))
                {
                    s.next = at + (30i64 << s.attempt).min(300);
                    s.attempt += 1;
                    s.status = "retry".into();
                }
            } else if matches!(s.status.as_str(), "running" | "queued") {
                s.status = "missing".into();
            }
            if !s.done() && at >= s.expires {
                s.status = "expired".into()
            }
            s.save(self.db, &id)?;
        }
        if let Some(slot) = due {
            if current.as_ref().is_none_or(|s| s.done() && s.slot != slot) {
                current = Some(State {
                    slot,
                    attempt: 0,
                    expires: at + 900,
                    next: at,
                    status: "waiting".into(),
                });
            }
        }
        let Some(mut s) = current else {
            return Ok("waiting".into());
        };
        if s.done() {
            return Ok(match s.status.as_str() {
                "expired" => "waiting".into(),
                "missing" => "error".into(),
                _ => s.status,
            });
        }
        if at < s.next {
            return Ok(s.status);
        }
        if !job.active(at, self.config.zone) || blocked {
            s.status = "blocked".into();
        } else {
            // Persist identity before contacting the worker. On a lost reply,
            // use the same unique request key, including after a restart.
            s.next = at + 30;
            s.status = "retry".into();
            s.save(self.db, &id)?;
            if submit(&key(&id, &s.slot, s.attempt), s.expires) {
                s.status = "queued".into()
            }
        }
        s.save(self.db, &id)?;
        Ok(s.status)
    }
}

fn tick(config: &Config, db: &Connection, stop: &AtomicBool) -> Result<Value> {
    tick_at(config, db, stop, &runner::path())
}

pub(crate) fn tick_at(
    config: &Config,
    db: &Connection,
    stop: &AtomicBool,
    path: &Path,
) -> Result<Value> {
    if !config.jobs.is_empty() {
        runner::resume(path).map_err(|_| DB)?;
    }
    let at = now();
    let session = if config.jobs.is_empty() {
        None
    } else {
        Session::open().ok()
    };
    let rows = if session.is_some() {
        crate::scan(false).unwrap_or_default()
    } else {
        vec![]
    };
    let health = watchdog::check(&config.health, &path.with_file_name("device-input"), stop);
    let pass = Tick { db, config, at };
    let mut jobs = vec![];
    for (i, job) in config.jobs.iter().enumerate() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let index = config
            .health
            .devices
            .iter()
            .position(|v| v == &job.serial)
            .ok_or(DB)?;
        let unavailable = [json!("ADB_UNAVAILABLE")];
        let issues = health["devices"][index]["issues"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&unavailable);
        let status=pass.advance(job,issues,|request,expires|{
            let allowed=||{
                let time=now();
                !stop.load(Ordering::Acquire)&&time>=at&&time-at<90&&time<expires&&job.active(time,config.zone)
                    &&session.as_ref().is_some_and(|s|s.check().is_ok())
            };
            if !allowed(){return false}
            let Ok(bindings)=crate::pilot_usb::targets(&rows,std::slice::from_ref(&job.serial)) else{return false};
            let Ok(child_guard)=Session::open() else{return false};
            let req=json!({"op":"start","instance":"native-usb","scenario":job.scenario,"version":job.version,
                "params":job.params,"bindings":bindings,"cli_key":request,"scheduled":true});
            runner::scheduled(&req,child_guard,allowed).is_ok_and(|r|r["run_id"].is_string())
        })?;
        jobs.push(pass.describe(job, i, index, &status, issues)?);
    }
    let mut report = json!({"timestamp":at,"jobs":jobs});
    if !stop.load(Ordering::Acquire) && health["cancelled"] == false {
        let hub_failed = config.check_hub
            && crate::hub_client::preflight(path.parent().ok_or(DB)?, true).is_err();
        if config.check_hub {
            report["hub"] = json!(if hub_failed { "HUB_UNAVAILABLE" } else { "ok" });
        }
        if config.telegram && !stop.load(Ordering::Acquire) {
            let status = notify(
                db,
                &config.health.devices,
                &health,
                hub_failed,
                now(),
                |message| !stop.load(Ordering::Acquire) && crate::telegram::send(message),
            )?;
            report["telegram"] = json!(status);
        }
    }
    report["health"] = health;
    Ok(report)
}

// The scheduler lock spans the whole pass. Do not hold a SQLite transaction
// over HTTP. Persist the retry deadline first so a crash cannot cause a storm.
fn notify(
    db: &Connection,
    devices: &[String],
    health: &Value,
    hub_failed: bool,
    at: i64,
    send: impl FnOnce(&str) -> bool,
) -> Result<&'static str> {
    let fleet = format!("{:x}", Sha256::digest(json!(devices).to_string()));
    let raw: Option<String> = db
        .query_row(
            "SELECT state FROM native_schedule_alerts WHERE id=1 AND fleet=?",
            [&fleet],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| DB)?;
    let previous: Value = match &raw {
        None => Value::Null,
        Some(s) => serde_json::from_str(s).map_err(|_| DB)?,
    };
    let save = |state: Value| -> Result<()> {
        db.execute("INSERT INTO native_schedule_alerts(id,fleet,state) VALUES(1,?,?) ON CONFLICT(id) DO UPDATE SET fleet=excluded.fleet,state=excluded.state",params![fleet,state.to_string()]).map_err(|_|DB)?;
        Ok(())
    };
    let mut pending = None;
    let (reserved, status) = crate::alerts::advance(&previous, health, hub_failed, at, |msg| {
        pending = Some(msg.to_owned());
        false
    });
    if reserved != previous {
        save(reserved)?;
    }
    let Some(message) = pending else {
        return Ok(status);
    };
    if !send(&message) {
        return Ok("failed");
    }
    let (confirmed, status) = crate::alerts::advance(&previous, health, hub_failed, at, |_| true);
    save(confirmed)?;
    Ok(status)
}

fn acquire(root: &Path) -> Result<File> {
    std::fs::create_dir_all(root).map_err(|_| DB)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("scheduler.lock"))
        .map_err(|_| DB)?;
    lock.try_lock()
        .map_err(|_| "Планировщик уже запущен или файл блокировки недоступен")?;
    Ok(lock)
}
pub struct Handle {
    stop: Arc<AtomicBool>,
    report: Arc<Mutex<Option<Value>>>,
    worker: thread::JoinHandle<()>,
}
impl Handle {
    pub fn latest(&self) -> Option<Value> {
        self.report.lock().ok()?.clone()
    }
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.worker.thread().unpark()
    }
    pub fn finished(&self) -> bool {
        self.worker.is_finished()
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.stop()
    }
}
pub fn start(config: Config) -> Result<Handle> {
    let lock = acquire(&crate::paths::storage_dir())?;
    let db = initialize(&runner::path())?;
    let stop = Arc::new(AtomicBool::new(false));
    let report = Arc::new(Mutex::new(None));
    let shared = report.clone();
    let cancel = stop.clone();
    let worker = thread::Builder::new()
        .name("scheduler".into())
        .spawn(move || {
            let _lock = lock;
            while !cancel.load(Ordering::Acquire) {
                let next = tick(&config, &db, &cancel);
                let failed = next.is_err();
                *shared.lock().unwrap() =
                    Some(next.unwrap_or_else(|_| json!({"timestamp":now(),"error":DB,"jobs":[]})));
                if failed {
                    break;
                }
                watchdog::wait_for_poll(config.health.poll_seconds, &cancel);
            }
        })
        .map_err(|_| "Не удалось запустить планировщик")?;
    Ok(Handle {
        stop,
        report,
        worker,
    })
}
pub fn once(config: &Config) -> Result<Value> {
    let _lock = acquire(&crate::paths::storage_dir())?;
    let db = initialize(&runner::path())?;
    tick(config, &db, &AtomicBool::new(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{journal::Journal, schedule::parse};
    fn config() -> Config {
        parse(br#"{"schedules":[{"id":"daily","serial":"PHONE","every_seconds":3600,"requires_network":true}]}"#).unwrap()
    }
    #[test]
    fn delivery_survives_restart_and_does_not_confuse_fleets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.sqlite3");
        let health = json!({"devices":[{"index":1,"issues":["BATTERY_OVERHEAT"]}]});
        let fleet = ["PRIVATE".to_string()];
        let db = initialize(&path).unwrap();
        assert_eq!(
            notify(&db, &fleet, &health, false, 100, |msg| {
                assert_eq!(msg, "Watchdog\nBATTERY_OVERHEAT");
                false
            })
            .unwrap(),
            "failed"
        );
        drop(db);
        let db = initialize(&path).unwrap();
        assert_eq!(
            notify(&db, &fleet, &health, false, 159, |_| panic!()).unwrap(),
            "cooldown"
        );
        assert_eq!(
            notify(&db, &fleet, &health, false, 160, |_| true).unwrap(),
            "sent"
        );
        drop(db);
        let db = initialize(&path).unwrap();
        assert_eq!(
            notify(&db, &fleet, &health, false, 222, |_| panic!()).unwrap(),
            "idle"
        );
        assert_eq!(
            notify(&db, &["OTHER".to_owned()], &health, false, 223, |_| true).unwrap(),
            "sent"
        );
    }
    fn save_run(path: &Path, id: &str, key: &str) {
        Journal::open(path).unwrap().enqueue(id,&json!({"scenario":"readiness","params":{"min_battery":20},"version":"1.0.0","bindings":{"PHONE":"7"},"scheduled":true,"cli_key":key})).unwrap();
    }
    #[test]
    fn lost_response_restart_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.sqlite3");
        let config = config();
        let job = &config.jobs[0];
        let db = initialize(&path).unwrap();
        let pass = Tick {
            db: &db,
            config: &config,
            at: 4000,
        };
        assert_eq!(
            pass.advance(job, &[], |key, _| {
                save_run(&path, "rust-1-2", key);
                false
            })
            .unwrap(),
            "retry"
        );
        drop(db);
        let db = initialize(&path).unwrap();
        let pass = Tick {
            db: &db,
            config: &config,
            at: 4050,
        };
        assert_eq!(pass.advance(job, &[], |_, _| panic!()).unwrap(), "queued");
        assert_eq!(
            active_attempt(&db, &fingerprint(job)).as_deref(),
            Some("rust-1-2")
        );
        let mut other = job.clone();
        other.params = json!({"min_battery":99});
        assert!(active_attempt(&db, &fingerprint(&other)).is_none());
        Journal::open(&path).unwrap().cancel("rust-1-2").unwrap();
        assert!(active_attempt(&db, &fingerprint(job)).is_none());
        assert_eq!(
            pass.advance(job, &[], |_, _| panic!()).unwrap(),
            "cancelled"
        );
        assert_eq!(
            pass.advance(job, &[], |_, _| panic!()).unwrap(),
            "cancelled"
        );
        let next = Tick { at: 7200, ..pass };
        assert_eq!(next.advance(job, &[], |_, _| true).unwrap(), "queued");
        assert_eq!(next.advance(job, &[], |_, _| panic!()).unwrap(), "error");
    }
    #[test]
    fn interruptions_have_bounded_retries_and_distinct_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.sqlite3");
        let db = initialize(&path).unwrap();
        let config = config();
        let job = &config.jobs[0];
        let mut keys = std::collections::BTreeSet::new();
        let mut pass = Tick {
            db: &db,
            config: &config,
            at: 4000,
        };
        for n in 0..3 {
            let id = format!("rust-100-{n}");
            assert_eq!(
                pass.advance(job, &[], |key, _| {
                    assert!(keys.insert(key.to_owned()));
                    save_run(&path, &id, key);
                    true
                })
                .unwrap(),
                "queued"
            );
            Journal::open(&path).unwrap().finish(&id).unwrap();
            let status = pass.advance(job, &[], |_, _| panic!()).unwrap();
            if n == 2 {
                assert_eq!(status, "failed");
                break;
            }
            assert_eq!(status, "retry");
            let info = pass.describe(job, 0, 1, &status, &[]).unwrap();
            assert_eq!(info["attempt"], n + 1);
            assert_eq!(info["retry_at"], pass.at + (30 << n));
            assert_eq!(info["device_index"], 2);
            assert!(!info.to_string().contains("PHONE"));
            pass.at += (30 << n) - 1;
            assert_eq!(pass.advance(job, &[], |_, _| panic!()).unwrap(), "retry");
            pass.at += 1;
        }
    }
    #[test]
    fn health_gates_do_not_replay_expired_slots() {
        let dir = tempfile::tempdir().unwrap();
        let db = initialize(&dir.path().join("runs.sqlite3")).unwrap();
        let config = config();
        let mut job = config.jobs[0].clone();
        let mut pass = Tick {
            db: &db,
            config: &config,
            at: 4000,
        };
        for code in [
            "USB_DISCONNECTED",
            "INPUT_RECONCILE",
            "BATTERY_OVERHEAT",
            "NETWORK_UNAVAILABLE",
            "PROXY_MISMATCH",
            "V2BOX_MISSING",
            "V2BOX_INACTIVE",
            "USB_SESSION_CHANGED",
        ] {
            assert_eq!(
                pass.advance(&job, &[json!(code)], |_, _| panic!()).unwrap(),
                "blocked"
            );
        }
        pass.at += 900;
        assert_eq!(pass.advance(&job, &[], |_, _| panic!()).unwrap(), "waiting");
        job.requires_network = false;
        pass.at = 7200;
        assert_eq!(
            pass.advance(
                &job,
                &[
                    json!("NETWORK_UNAVAILABLE"),
                    json!("PROXY_MISMATCH"),
                    json!("V2BOX_INACTIVE"),
                    json!("V2BOX_MISSING")
                ],
                |_, _| true
            )
            .unwrap(),
            "queued"
        );
    }
    #[test]
    fn report_only_names_conditions_that_prevent_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let db = initialize(&dir.path().join("runs.sqlite3")).unwrap();
        let config = config();
        let pass = Tick {
            db: &db,
            config: &config,
            at: 4000,
        };
        let issues = [json!("NETWORK_UNAVAILABLE"), json!("BATTERY_LOW")];
        for network in [true, false] {
            let mut job = config.jobs[0].clone();
            job.requires_network = network;
            let status = pass.advance(&job, &issues, |_, _| panic!()).unwrap();
            let row = pass.describe(&job, 1, 0, &status, &issues).unwrap();
            assert_eq!(row["status"], "blocked");
            assert_eq!(row["device_index"], 1);
            assert_eq!(row["index"], 2);
            assert_eq!(
                row["blockers"],
                if network {
                    json!(issues)
                } else {
                    json!(["BATTERY_LOW"])
                }
            );
            assert!(!row.to_string().contains("PHONE"));
        }
    }

    #[test]
    fn unchanged_block_does_not_rewrite_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let db = initialize(&dir.path().join("runs.sqlite3")).unwrap();
        let config = config();
        let pass = Tick {
            db: &db,
            config: &config,
            at: 4000,
        };
        for _ in 0..10 {
            pass.advance(
                &config.jobs[0],
                &[json!("USB_DISCONNECTED")],
                |_, _| panic!(),
            )
            .unwrap();
        }
        assert_eq!(db.total_changes(), 1);
    }

    #[test]
    fn only_one_scheduler_per_profile() {
        let root = tempfile::tempdir().unwrap();
        let owner = acquire(root.path()).unwrap();
        assert!(acquire(root.path()).is_err());
        drop(owner);
        assert!(acquire(root.path()).is_ok());
    }
}
