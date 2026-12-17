//! Commands share the same journal, worker handshake and USB checks as the GUI.
use crate::{journal::Journal, pilot_usb, runner};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    path::Path,
    time::{Duration, Instant},
};

type Failure = (i32, &'static str);
const BAD: Failure = (1, "Проверьте параметры команды");
const MISSING: Failure = (2, "Запуск не найден");
const DB: Failure = (
    3,
    "Журнал недоступен или идентификатор запроса уже занят другим планом",
);
const USB: Failure = (3, "Проверьте подключения и повторите подготовку плана USB");

pub fn execute(args: &[OsString]) -> Result<Value, Failure> {
    let path = runner::path();
    let op = args.first().and_then(|v| v.to_str()).ok_or(BAD)?;
    if op == "--active" {
        if args.len() != 1 {
            return Err(BAD);
        }
        if !path.try_exists().map_err(|_| DB)? {
            return Ok(json!({"runs":[]}));
        }
        let db =
            rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|_| DB)?;
        db.busy_timeout(Duration::from_millis(200))
            .map_err(|_| DB)?;
        let list=crate::reports::active(&db).map_err(|_|DB)?.into_iter().map(|r|json!({"run_id":r.id,"scenario":r.scenario,"status":r.status,"done":r.done,"total":r.total,"cancel_requested":r.cancelling})).collect::<Vec<_>>();
        return Ok(json!({"runs":list}));
    }
    if op == "--cancel" {
        let [_, id] = args else { return Err(BAD) };
        let id = id
            .to_str()
            .filter(|s| {
                s.starts_with("rust-")
                    && s.len() <= 96
                    && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
            .ok_or(BAD)?;
        if !path.try_exists().map_err(|_| DB)? {
            return Err(MISSING);
        }
        let db = Journal::existing(&path, true).map_err(|_| DB)?;
        match db.status(id) {
            Err(rusqlite::Error::QueryReturnedNoRows) => return Err(MISSING),
            Err(_) => return Err(DB),
            Ok(_) => {}
        }
        let accepted = db.cancel(id).map_err(|_| DB)?;
        return Ok(json!({"run_id":id,"cancel_requested":accepted}));
    }
    if !matches!(op, "--plan" | "--start" | "--check") {
        return Err(BAD);
    }
    let mut plan = crate::run_args::parse(args).map_err(|msg| (1, msg))?;
    if op == "--plan" {
        if plan["snapshot_usb"] == true {
            let devices: Vec<String> =
                serde_json::from_value(plan["devices"].clone()).map_err(|_| BAD)?;
            let rows = crate::scan(false).map_err(|_| USB)?;
            plan["bindings"] = json!(pilot_usb::targets(&rows, &devices).map_err(|_| USB)?);
            runner::validate(&plan).map_err(|_| BAD)?;
        }
        return Ok(plan);
    }
    let mut req = json!({"op":"plan","scenario":plan["scenario"],"params":plan["params"],"version":plan["version"],"bindings":plan["bindings"]});
    if let Some(key) = plan["request_id"].as_str() {
        req["cli_key"] = key.into()
    }
    runner::validate(&req).map_err(|_| BAD)?;
    let result = submit(&path, req)?;
    let id = result["run_id"].as_str().ok_or(DB)?;
    if op == "--start" {
        return Ok(result);
    }
    // Wait only on this run. A dead worker must be recovered, never resubmitted.
    let db = Journal::existing(&path, false).map_err(|_| DB)?;
    let mut recovery = Instant::now();
    loop {
        let status = db.status(id).map_err(|_| DB)?;
        if !matches!(status.as_str(), "queued" | "running") {
            return crate::reports::read(&[
                "--status".into(),
                path.as_os_str().to_owned(),
                id.into(),
            ])
            .map_err(|_| DB);
        }
        if Instant::now() >= recovery {
            runner::resume(&path).map_err(|_| DB)?;
            recovery = Instant::now() + Duration::from_secs(2);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn submit(path: &Path, mut req: Value) -> Result<Value, Failure> {
    if req.get("cli_key").is_some() && path.try_exists().map_err(|_| DB)? {
        let db = Journal::existing(path, false).map_err(|_| DB)?;
        if let Some(id) = db.previous_request(&req).map_err(|_| DB)? {
            return Ok(json!({"run_id":id,"reused":true}));
        }
    }
    let checked = runner::handle(&req).map_err(|_| USB)?;
    req["op"] = "start".into();
    req["instance"] = checked["instance"].clone();
    let response = runner::handle(&req).map_err(|_| {
        (
            3,
            "Не удалось получить ответ исполнителя. Проверьте журнал перед повтором.",
        )
    })?;
    if !response["run_id"].is_string() {
        return Err((
            3,
            "Исполнитель не подтвердил запуск. Проверьте журнал и подключение USB.",
        ));
    }
    Ok(response)
}

#[test]
fn concurrent_retries_claim_only_one_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs.sqlite3");
    let req = json!({"cli_key":"ticket-42","scenario":"readiness","version":"1.0.0","params":{"min_battery":20},"bindings":{"a":"7"}});
    let db = Journal::open(&path).unwrap();
    let barrier = std::sync::Barrier::new(4);
    let results = std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..4)
            .map(|i| {
                let other = Journal::open(&path).unwrap();
                let sync = &barrier;
                let data = &req;
                scope.spawn(move || {
                    sync.wait();
                    other.enqueue(&format!("rust-123-{i}"), data).is_ok()
                })
            })
            .collect();
        jobs.into_iter()
            .map(|j| j.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|ok| **ok).count(), 1);
    let id = db.previous_request(&req).unwrap().unwrap();
    assert_eq!(db.managed_runs().unwrap(), std::slice::from_ref(&id));
    assert!(db.cancel(&id).unwrap());
    assert_eq!(
        submit(&path, req.clone()).unwrap(),
        json!({"run_id":id,"reused":true})
    );
    for (field, change) in [
        ("bindings", json!({"a":"8"})),
        ("scenario", json!("phone_diagnostics")),
        ("params", json!({"min_battery":21})),
        ("version", json!("2")),
    ] {
        let mut changed = req.clone();
        changed[field] = change;
        assert_eq!(submit(&path, changed), Err(DB));
    }
    assert_eq!(db.status(&id).unwrap(), "cancelled");
}
