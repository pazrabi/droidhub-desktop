#![cfg(feature = "eframe")]

use droidhub_core::{input, journal::Journal};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const BIN: &str = env!("CARGO_BIN_EXE_droidhub-core");
const STORAGE_NAME: &str = "Данные DroidHub тест";

struct Reply {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Reply {
    fn json(&self) -> Value {
        assert_eq!(self.code, 0, "stderr: {}", self.stderr);
        serde_json::from_str(self.stdout.trim())
            .unwrap_or_else(|e| panic!("invalid json {e}: {:?}", self.stdout))
    }
}

fn o(text: &str) -> &OsStr {
    OsStr::new(text)
}

fn cli(cwd: &Path, args: &[&OsStr]) -> Reply {
    let out = Command::new(BIN)
        .current_dir(cwd)
        .env("PATH", "")
        .args(args)
        .output()
        .expect("run droidhub-core");
    Reply {
        code: out.status.code().expect("exit status"),
        stdout: String::from_utf8(out.stdout).unwrap(),
        stderr: String::from_utf8(out.stderr).unwrap(),
    }
}

fn new_storage(root: &Path) -> PathBuf {
    let storage = root.join(STORAGE_NAME);
    fs::create_dir_all(&storage).unwrap();
    storage
}

fn assert_no_private_data(text: &str) {
    for needle in ["SECRET", "TOKEN", "\"params\"", "\"result\"", "\"steps\""] {
        assert!(!text.contains(needle), "response leaked {needle}: {text}");
    }
}

struct Fixture {
    root: tempfile::TempDir,
    db: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let db = new_storage(root.path()).join("runs.sqlite3");
        {
            let j = Journal::open(&db).unwrap();
            let req = |scenario: &str, params: Value, bindings: Value| json!({"scenario": scenario, "version": "1.0.0", "params": params, "bindings": bindings});
            j.begin(
                "run-a",
                &req(
                    "usb_diagnostics",
                    json!({"token": "SECRET_PARAM_TOKEN"}),
                    json!({"Phone-A": "1", "Phone-B": "2"}),
                ),
            )
            .unwrap();
            j.begin(
                "run-b",
                &req(
                    "readiness",
                    json!({"secret": "SECRET"}),
                    json!({"Phone-C": "3"}),
                ),
            )
            .unwrap();
            j.begin(
                "run-slow",
                &req(
                    "readiness",
                    json!({"note": "SECRET"}),
                    json!({"S1": "4", "S2": "5"}),
                ),
            )
            .unwrap();
            j.begin(
                "run-finish",
                &req("readiness", json!({}), json!({"S3": "6"})),
            )
            .unwrap();
            let rec =
                |id: &str, serial: &str, result: Value| j.record(id, serial, &result).unwrap();
            rec(
                "run-a",
                "Phone-A",
                json!({"status": "succeeded", "code": "OK", "step": "battery_check", "battery": 88, "steps": [{"detail": "SECRET_RESULT_TOKEN"}], "device_id": "Phone-A"}),
            );
            rec(
                "run-slow",
                "S1",
                json!({"status": "succeeded", "code": "OK", "step": "connect", "battery": 41}),
            );
            rec(
                "run-a",
                "Phone-B",
                json!({"status": "failed", "code": "LOW_BATTERY", "step": "battery_check", "battery": 150}),
            );
            rec(
                "run-slow",
                "S2",
                json!({"status": "failed", "code": "USB_TIMEOUT", "step": "connect"}),
            );
            assert_eq!(j.finish("run-finish").unwrap(), "failed");
        }
        Connection::open(&db).unwrap().execute_batch("UPDATE runs SET created_at = CASE run_id WHEN 'run-a' THEN 500 WHEN 'run-b' THEN 500 WHEN 'run-slow' THEN 400 ELSE 300 END").unwrap();
        Self { root, db }
    }
}

#[test]
fn scenarios_are_embedded_and_bad_arguments_exit_1() {
    let root = tempfile::tempdir().unwrap();
    let scenarios = cli(root.path(), &[o("--scenarios")]).json();
    let list = scenarios["scenarios"].as_array().expect("scenarios array");
    assert!(!list.is_empty() && list.iter().any(|s| s["id"] == "usb_diagnostics"));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);

    let db = new_storage(root.path()).join("runs.sqlite3");
    let p = db.as_os_str();
    let cases: &[&[&OsStr]] = &[
        &[o("--history")],
        &[o("--history"), p, o("--limit"), o("0")],
        &[o("--history"), p, o("--limit"), o("101")],
        &[o("--history"), p, o("--limit"), o("-1")],
        &[o("--history"), p, o("--limit"), o("abc")],
        &[
            o("--history"),
            p,
            o("--limit"),
            o("1"),
            o("--limit"),
            o("2"),
        ],
        &[o("--history"), p, o("--before"), o("500")],
        &[o("--history"), p, o("--after"), o("1")],
        &[o("--status"), p],
        &[o("--status"), p, o("run-a"), o("--limit"), o("5")],
        &[o("--status"), p, o("")],
        &[o("--events"), p],
        &[o("--events"), p, o("run-a"), o("--after"), o("-1")],
        &[
            o("--events"),
            p,
            o("run-a"),
            o("--before"),
            o("500"),
            o("run-a"),
        ],
        &[
            o("--events"),
            p,
            o("run-a"),
            o("--limit"),
            o("100"),
            o("--limit"),
            o("1"),
        ],
    ];
    for args in cases {
        let reply = cli(root.path(), args);
        assert_eq!(reply.code, 1, "{args:?}: {}", reply.stderr);
        assert!(reply.stdout.is_empty() && !reply.stderr.is_empty());
        assert!(!db.exists(), "arguments must fail before touching the path");
    }
}

#[test]
fn missing_paths_are_not_created_and_exit_2() {
    let root = tempfile::tempdir().unwrap();
    let storage = new_storage(root.path());
    let db = storage.join("runs.sqlite3");
    assert_eq!(
        cli(root.path(), &[o("--history"), db.as_os_str()]).json(),
        json!({"runs": [], "next_before": null})
    );
    assert_eq!(fs::read_dir(&storage).unwrap().count(), 0);
    for args in [
        vec![o("--status"), db.as_os_str(), o("run-a")],
        vec![o("--events"), db.as_os_str(), o("run-a")],
    ] {
        let reply = cli(root.path(), &args);
        assert_eq!(reply.code, 2, "{}", reply.stderr);
        assert!(reply.stdout.is_empty() && !reply.stderr.is_empty());
        assert!(!db.exists());
    }
    let absent = root.path().join("нет папки").join("runs.sqlite3");
    assert_eq!(
        cli(
            root.path(),
            &[o("--status"), absent.as_os_str(), o("run-a")]
        )
        .code,
        2
    );
    assert!(!absent.parent().unwrap().exists());

    let fixture = Fixture::new();
    for op in ["--status", "--events"] {
        let reply = cli(
            fixture.root.path(),
            &[o(op), fixture.db.as_os_str(), o("missing-run")],
        );
        assert_eq!(reply.code, 2, "{op}: {}", reply.stderr);
        assert!(reply.stdout.is_empty());
    }
}

#[test]
fn history_pages_tied_timestamps_and_status_hides_private_fields() {
    let f = Fixture::new();
    let db = f.db.as_os_str();
    let before = fs::read(&f.db).unwrap();
    let all = cli(f.root.path(), &[o("--history"), db]);
    assert_no_private_data(&all.stdout);
    let data = all.json();
    let summary: Vec<_> = data["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["run_id"].as_str().unwrap(),
                r["scenario"].as_str().unwrap(),
                r["created_at"].as_i64().unwrap(),
                r["status"].as_str().unwrap(),
                r["target_count"].as_i64().unwrap(),
                r["parent_run_id"].is_null(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("run-b", "readiness", 500i64, "running", 1i64, true),
            ("run-a", "usb_diagnostics", 500i64, "partial", 2i64, true),
            ("run-slow", "readiness", 400i64, "partial", 2i64, true),
            ("run-finish", "readiness", 300i64, "failed", 1i64, true),
        ]
    );

    let expected = [
        ("run-b", json!([500, "run-b"])),
        ("run-a", json!([500, "run-a"])),
        ("run-slow", json!([400, "run-slow"])),
        ("run-finish", Value::Null),
    ];
    let mut seen = Vec::new();
    let mut cursor: Option<(i64, String)> = None;
    for (expected_id, expected_next) in &expected {
        let time;
        let mut args: Vec<&OsStr> = vec![o("--history"), db, o("--limit"), o("1")];
        if let Some((created, run)) = &cursor {
            time = created.to_string();
            args.extend([o("--before"), o(&time), o(run)]);
        }
        let page = cli(f.root.path(), &args).json();
        assert_eq!(page["runs"].as_array().unwrap().len(), 1);
        assert_eq!(page["runs"][0]["run_id"], *expected_id);
        assert_eq!(page["next_before"], *expected_next);
        seen.push(page["runs"][0]["run_id"].as_str().unwrap().to_owned());
        cursor = page["next_before"]
            .as_array()
            .map(|n| (n[0].as_i64().unwrap(), n[1].as_str().unwrap().to_owned()));
    }
    assert_eq!(seen.join(","), "run-b,run-a,run-slow,run-finish");

    let status = cli(f.root.path(), &[o("--status"), db, o("run-a")]);
    assert_no_private_data(&status.stdout);
    let status = status.json();
    assert_eq!(status["run_id"], "run-a");
    assert_eq!(
        (status["scenario"].as_str(), status["status"].as_str()),
        (Some("usb_diagnostics"), Some("partial"))
    );
    assert_eq!(
        (
            status["created_at"].as_i64(),
            status["parent_run_id"].is_null()
        ),
        (Some(500), true)
    );
    let targets = status["targets"].as_array().unwrap();
    let mut ids: Vec<_> = targets
        .iter()
        .map(|t| t["device_id"].as_str().unwrap())
        .collect();
    ids.sort();
    assert_eq!(ids.join(","), "Phone-A,Phone-B");
    let a = targets
        .iter()
        .find(|t| t["device_id"] == "Phone-A")
        .unwrap();
    assert_eq!(
        a,
        &json!({"device_id": "Phone-A", "status": "succeeded", "code": "OK", "step": "battery_check", "battery": 88})
    );
    let b = targets
        .iter()
        .find(|t| t["device_id"] == "Phone-B")
        .unwrap();
    assert_eq!(
        b,
        &json!({"device_id": "Phone-B", "status": "failed", "code": "LOW_BATTERY", "step": "battery_check", "battery": null})
    );
    let slow = cli(f.root.path(), &[o("--status"), db, o("run-slow")]).json();
    assert_eq!(slow["targets"].as_array().unwrap().len(), 2);
    assert!(slow["targets"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["device_id"] == "S1" || t["device_id"] == "S2"));
    assert_eq!(fs::read(&f.db).unwrap(), before);
}

#[test]
fn events_paginate_over_cursor_gaps_and_status_changes_between_calls() {
    let f = Fixture::new();
    let db = f.db.as_os_str();
    let before = fs::read(&f.db).unwrap();

    let events = cli(f.root.path(), &[o("--events"), db, o("run-a")]);
    assert_no_private_data(&events.stdout);
    let events = events.json();
    assert_eq!(
        (events["run_id"].as_str(), events["status"].as_str()),
        (Some("run-a"), Some("partial"))
    );
    let list = events["events"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["cursor"], 1);
    assert_eq!(
        (
            list[0]["device_id"].as_str(),
            list[0]["status"].as_str(),
            list[0]["code"].as_str()
        ),
        (Some("Phone-A"), Some("succeeded"), Some("OK"))
    );
    assert!(list[0]["step_id"].is_null() && list[0]["created_at"].is_i64());
    assert_eq!(list[1]["cursor"], 3);
    assert_eq!(
        (list[1]["device_id"].as_str(), list[1]["code"].as_str()),
        (Some("Phone-B"), Some("LOW_BATTERY"))
    );
    assert_eq!(events["next_cursor"], 3);

    let page1 = cli(
        f.root.path(),
        &[o("--events"), db, o("run-slow"), o("--limit"), o("1")],
    )
    .json();
    assert_eq!(
        (
            page1["events"][0]["cursor"].as_i64(),
            page1["next_cursor"].as_i64()
        ),
        (Some(2), Some(2))
    );
    let page2 = cli(
        f.root.path(),
        &[
            o("--events"),
            db,
            o("run-slow"),
            o("--after"),
            o("2"),
            o("--limit"),
            o("1"),
        ],
    )
    .json();
    assert_eq!(
        (
            page2["events"].as_array().unwrap().len(),
            page2["events"][0]["cursor"].as_i64(),
            page2["next_cursor"].as_i64()
        ),
        (1usize, Some(4), Some(4))
    );
    assert_eq!(page2["events"][0]["status"], "failed");
    let done = cli(
        f.root.path(),
        &[o("--events"), db, o("run-slow"), o("--after"), o("4")],
    )
    .json();
    assert!(done["events"].as_array().unwrap().is_empty() && done["next_cursor"] == 4);
    // Cursor 3 belongs to run-a, so run-slow jumps straight from 2 to 4.
    let gap = cli(
        f.root.path(),
        &[o("--events"), db, o("run-slow"), o("--after"), o("3")],
    )
    .json();
    assert_eq!(gap["events"][0]["cursor"], 4);
    let empty = cli(
        f.root.path(),
        &[o("--events"), db, o("run-b"), o("--after"), o("7")],
    )
    .json();
    assert!(
        empty["status"] == "running"
            && empty["events"].as_array().unwrap().is_empty()
            && empty["next_cursor"] == 7
    );
    let finished = cli(f.root.path(), &[o("--events"), db, o("run-finish")]).json();
    assert_eq!(
        (
            finished["events"][0]["cursor"].as_i64(),
            finished["events"][0]["code"].as_str()
        ),
        (Some(5), Some("RUN_INTERRUPTED"))
    );
    assert_eq!(fs::read(&f.db).unwrap(), before);

    let journal = Journal::open(&f.db).unwrap();
    journal.begin("run-live", &json!({"scenario": "readiness", "version": "1.0.0", "params": {}, "bindings": {"P1": "7", "P2": "8"}})).unwrap();
    let running = cli(f.root.path(), &[o("--status"), db, o("run-live")]).json();
    assert!(
        running["status"] == "running"
            && running["targets"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t["status"] == "queued")
    );
    journal
        .record(
            "run-live",
            "P1",
            &json!({"status": "succeeded", "code": "OK"}),
        )
        .unwrap();
    assert_eq!(
        cli(f.root.path(), &[o("--status"), db, o("run-live")]).json()["status"],
        "running"
    );
    journal
        .record(
            "run-live",
            "P2",
            &json!({"status": "failed", "code": "USB_TIMEOUT"}),
        )
        .unwrap();
    let settled = cli(f.root.path(), &[o("--status"), db, o("run-live")]).json();
    assert_eq!(settled["status"], "partial");
    let mut ids: Vec<_> = settled["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["device_id"].as_str().unwrap())
        .collect();
    ids.sort();
    assert_eq!(ids.join(","), "P1,P2");
    let live_events = cli(f.root.path(), &[o("--events"), db, o("run-live")]).json();
    assert_eq!(
        (
            live_events["events"].as_array().unwrap().len(),
            live_events["next_cursor"].as_i64()
        ),
        (2usize, Some(7))
    );
}

#[test]
fn broken_or_incompatible_journals_exit_3_and_sql_ids_are_plain() {
    let f = Fixture::new();
    let root = f.root.path();
    let garbage = root.join("битый журнал.sqlite3");
    fs::write(&garbage, b"not a sqlite database").unwrap();
    let empty = root.join("пустой.sqlite3");
    fs::write(&empty, b"").unwrap();
    let v2 = root.join("версия 2.sqlite3");
    fs::copy(&f.db, &v2).unwrap();
    Connection::open(&v2)
        .unwrap()
        .execute_batch("UPDATE schema_meta SET value='2' WHERE key='schema_version'")
        .unwrap();
    let foreign = root.join("чужая.sqlite3");
    Connection::open(&foreign)
        .unwrap()
        .execute_batch("CREATE TABLE other(x INTEGER)")
        .unwrap();
    for path in [&garbage, &empty, &v2, &foreign] {
        let bytes = fs::read(path).unwrap();
        for op in ["--history", "--status", "--events"] {
            let mut args: Vec<&OsStr> = vec![o(op), path.as_os_str()];
            if op != "--history" {
                args.push(o("run-a"));
            }
            let reply = cli(root, &args);
            assert_eq!(reply.code, 3, "{op} {}: {}", path.display(), reply.stderr);
            assert!(reply.stdout.is_empty() && !reply.stderr.is_empty());
        }
        assert_eq!(
            fs::read(path).unwrap(),
            bytes,
            "read attempt modified {}",
            path.display()
        );
    }
    for id in [
        "' OR 1=1 --",
        "run-a' OR '1'='1",
        "run-a'; DELETE FROM runs; --",
        "x' UNION SELECT * FROM runs --",
    ] {
        for op in ["--status", "--events"] {
            let reply = cli(root, &[o(op), f.db.as_os_str(), o(id)]);
            assert_eq!(reply.code, 2, "{op} {id}: {}", reply.stderr);
            assert!(reply.stdout.is_empty(), "leaked output for {id}");
        }
    }
    assert_eq!(
        cli(root, &[o("--history"), f.db.as_os_str()]).json()["runs"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}

#[test]
fn input_status_reports_pending_intent_without_mutating_it() {
    let root = tempfile::tempdir().unwrap();
    let storage = new_storage(root.path());
    let dir = storage.as_os_str();
    let serial = "R58M123ABC";

    assert_eq!(
        cli(root.path(), &[o("--input-status"), dir, o(serial)]).json(),
        json!({"pending": null})
    );
    assert_eq!(
        cli(root.path(), &[o("--input-status"), dir, o("A';--")]).json(),
        json!({"pending": null})
    );
    // Merely reading an absent intent creates neither the journal nor lock files.
    assert_eq!(fs::read_dir(&storage).unwrap().count(), 0);

    let device_input = storage.join("device-input");
    let lease = input::claim(&device_input, serial).expect("claim input ownership");
    let intent = lease.begin("tap").expect("begin intent");
    drop(lease);
    let db = storage.join("usb-input.sqlite3");
    assert!(device_input.is_dir());
    let before = fs::read(&db).unwrap();

    let expected = json!({"pending": {"id": intent, "action": "tap", "status": "unknown"}});
    for _ in 0..2 {
        assert_eq!(
            cli(root.path(), &[o("--input-status"), dir, o(serial)]).json(),
            expected
        );
    }
    assert_eq!(fs::read(&db).unwrap(), before);
    assert_eq!(
        cli(root.path(), &[o("--input-status"), dir, o("OTHER_SERIAL")]).json(),
        json!({"pending": null})
    );
    assert_eq!(fs::read(&db).unwrap(), before);

    for args in [
        vec![o("--input-status"), dir, o("emulator-5554")],
        vec![o("--input-status"), dir, o("A B")],
        vec![o("--input-status"), dir, o(serial), o("extra")],
        vec![o("--input-status"), dir],
    ] {
        let reply = cli(root.path(), &args);
        assert_eq!(reply.code, 1, "{args:?}: {}", reply.stderr);
        assert!(!reply.stderr.is_empty());
    }
    let missing = root.path().join("Нет такой папки данных");
    assert_eq!(
        cli(
            root.path(),
            &[o("--input-status"), missing.as_os_str(), o(serial)]
        )
        .code,
        1
    );
    assert!(!missing.exists());
}

#[test]
fn report_rebuilds_measurements_without_device_or_run_identity() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let db = dir.join("Проверка данных.sqlite3");
    let run = "PRIVATE-run";
    let args = [o("--report"), db.as_os_str(), o(run)];
    assert_eq!(cli(dir, &args[..2]).code, 1);
    assert_eq!(
        cli(dir, &[args[0], args[1], args[2], o("--limit"), o("1")]).code,
        1
    );
    assert_eq!(cli(dir, &args).code, 2);
    assert!(!db.exists());
    {
        let j = Journal::open(&db).unwrap();
        j.begin(run,&json!({"scenario":"phone_diagnostics","version":"1.0.0","params":{"note":"PRIVATE"},"bindings":{"A-PRIVATE":"1","B-PRIVATE":"2"}})).unwrap();
        j.record(run,"B-PRIVATE",&json!({"status":"failed","steps":[{"id":"PRIVATE","status":"failed"}],"code":"PRIVATE"})).unwrap();
        j.record(
            run,
            "A-PRIVATE",
            &json!({"status":"succeeded","steps":[
 {"id":"android_version","status":"succeeded","version":"14","summary":"PRIVATE"},
 {"id":"battery","status":"succeeded","level":71,"health":"PRIVATE","value":"PRIVATE"},
 {"id":"network","status":"skipped","summary":"PRIVATE","transport":"WIFI"},
 {"id":"hardware","status":"succeeded","declared":{"PRIVATE":true}}]}),
        )
        .unwrap();
        j.finish(run).unwrap();
    }
    let before = fs::read(&db).unwrap();
    let reply = cli(dir, &args);
    assert!(!reply.stdout.contains("PRIVATE") && !reply.stderr.contains("PRIVATE"));
    let v = reply.json();
    assert_eq!(v["status"], "partial");
    assert_eq!(v["targets"][0]["device_label"], "Device 1");
    let steps = &v["targets"][0]["steps"];
    assert_eq!(steps[0]["summary"], "Android 14");
    assert_eq!(steps[1]["summary"], "71%");
    assert!(steps[2].get("summary").is_none());
    assert!(steps[3].get("summary").is_none());
    assert_eq!(v["targets"][1]["steps"], json!([]));
    assert_eq!(v["targets"][1]["status"], "failed");
    assert!(
        cli(dir, &[o("--status"), args[1], args[2]]).json()["targets"][0]
            .get("steps")
            .is_none()
    );
    assert_eq!(cli(dir, &[args[0], args[1], o("missing")]).code, 2);
    assert_eq!(fs::read(&db).unwrap(), before);
    let conn = Connection::open(&db).unwrap();
    conn.execute("UPDATE runs SET scenario='PRIVATE'", [])
        .unwrap();
    let bad = cli(dir, &args);
    assert_eq!(bad.code, 3);
    assert!(!bad.stderr.contains("PRIVATE"));
}
