#![cfg(feature = "eframe")]

use droidhub_core::journal::Journal;
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const BIN: &str = env!("CARGO_BIN_EXE_droidhub-core");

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

    fn failed(&self, code: i32, forbidden: &[&str]) {
        assert_eq!(
            self.code, code,
            "stdout: {} stderr: {}",
            self.stdout, self.stderr
        );
        assert!(self.stdout.is_empty(), "unexpected stdout: {}", self.stdout);
        assert!(!self.stderr.is_empty(), "missing error message");
        for &needle in forbidden {
            assert!(
                !self.stdout.contains(needle) && !self.stderr.contains(needle),
                "leaked {needle}: {} {}",
                self.stdout,
                self.stderr
            );
        }
    }
}

fn storage_dir(root: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        root.join("home")
            .join("Library")
            .join("Application Support")
            .join(if cfg!(feature = "mac-lab") {
                "DroidHub Rust Lab"
            } else {
                "DroidHub"
            })
    }
    #[cfg(target_os = "windows")]
    {
        root.join("local-app-data").join("DroidHub")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        root.join("xdg-config").join("DroidHub")
    }
}

struct Sandbox {
    root: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
        }
    }

    fn root(&self) -> &Path {
        self.root.path()
    }

    fn dir(&self, name: &str) -> PathBuf {
        let path = self.root().join(name);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn run(&self, args: &[&str]) -> Reply {
        let out = Command::new(BIN)
            .current_dir(self.root())
            .env("PATH", self.dir("path"))
            .env("HOME", self.dir("home"))
            .env("USERPROFILE", self.dir("profile"))
            .env("LOCALAPPDATA", self.dir("local-app-data"))
            .env("XDG_CONFIG_HOME", self.dir("xdg-config"))
            .env_remove("APPDATA")
            .env_remove("HOMEDRIVE")
            .env_remove("HOMEPATH")
            .args(args)
            .output()
            .expect("run droidhub-core");
        Reply {
            code: out.status.code().expect("exit status"),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    fn db(&self) -> PathBuf {
        storage_dir(self.root()).join("native-runs.sqlite3")
    }
}

fn scenario(id: &str) -> Value {
    let catalog: Value = serde_json::from_str(include_str!("../scenarios.json")).unwrap();
    catalog["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap_or_else(|| panic!("missing scenario {id}"))
        .clone()
}

fn defaults(id: &str) -> Value {
    let params: serde_json::Map<String, Value> = scenario(id)["parameters"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, field)| (key.clone(), field["default"].clone()))
        .collect();
    Value::Object(params)
}

fn expected_plan(id: &str, devices: &[&str], params: Value) -> Value {
    let version = scenario(id)["version"].clone();
    json!({
        "scenario": id,
        "version": version,
        "params": params,
        "devices": devices,
        "bindings": {},
        "snapshot_usb": false,
        "request_id": null,
    })
}

fn plan_args<'a>(devices: &[&'a str], scenario: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["--plan"];
    for device in devices {
        args.extend(["--device", *device]);
    }
    args.extend(["--scenario", scenario]);
    args.extend_from_slice(extra);
    args
}

fn single_binding(serial: &str, transport: &str) -> Value {
    let mut map = serde_json::Map::new();
    map.insert(serial.to_owned(), json!(transport));
    Value::Object(map)
}

fn enqueue(journal: &Journal, id: &str, serial: &str, transport: &str) {
    journal
        .enqueue(
            id,
            &json!({
                "scenario": "readiness",
                "version": "1.0.0",
                "params": {"min_battery": 20},
                "bindings": single_binding(serial, transport),
            }),
        )
        .unwrap();
}

#[test]
fn plan_returns_catalog_versions_and_parameters_without_side_effects() {
    let s = Sandbox::new();
    let cases = [
        (
            vec!["--plan", "--device", "SERIAL1"],
            expected_plan("readiness", &["SERIAL1"], defaults("readiness")),
        ),
        (
            vec!["--plan", "--device", "SERIAL1", "--device", "SERIAL2"],
            expected_plan("readiness", &["SERIAL1", "SERIAL2"], defaults("readiness")),
        ),
        (
            plan_args(&["SERIAL1"], "readiness", &["--min-battery", "7"]),
            expected_plan("readiness", &["SERIAL1"], json!({"min_battery": 7})),
        ),
        (
            plan_args(&["SERIAL1"], "usb_diagnostics", &[]),
            expected_plan("usb_diagnostics", &["SERIAL1"], defaults("usb_diagnostics")),
        ),
        (
            plan_args(&["SERIAL1"], "usb_diagnostics", &["--check-frame"]),
            expected_plan(
                "usb_diagnostics",
                &["SERIAL1"],
                json!({"check_frame": true}),
            ),
        ),
        (
            plan_args(&["SERIAL1"], "phone_diagnostics", &[]),
            expected_plan(
                "phone_diagnostics",
                &["SERIAL1"],
                defaults("phone_diagnostics"),
            ),
        ),
        (
            plan_args(&["SERIAL1"], "full_diagnostics", &[]),
            expected_plan(
                "full_diagnostics",
                &["SERIAL1"],
                defaults("full_diagnostics"),
            ),
        ),
        (
            plan_args(&["SERIAL1"], "full_diagnostics", &["--min-battery", "5"]),
            expected_plan(
                "full_diagnostics",
                &["SERIAL1"],
                json!({"min_battery": 5, "check_control": false}),
            ),
        ),
        (
            plan_args(&["SERIAL1"], "package_check", &[]),
            expected_plan("package_check", &["SERIAL1"], defaults("package_check")),
        ),
        (
            plan_args(
                &["SERIAL1"],
                "package_check",
                &["--package", "com.example.demo"],
            ),
            expected_plan(
                "package_check",
                &["SERIAL1"],
                json!({"package": "com.example.demo"}),
            ),
        ),
    ];
    for (args, expected) in cases {
        assert_eq!(s.run(&args).json(), expected, "args: {args:?}");
    }
    assert!(!s.db().exists(), "plan must not create a journal");
}

#[test]
fn invalid_plan_arguments_exit_1_without_leaking_serials() {
    let s = Sandbox::new();
    let serial = "PRIVATE_PLAN_SERIAL";
    let spaced = format!(" {serial}");
    let cases: Vec<Vec<&str>> = vec![
        vec!["--plan"],
        vec!["--plan", "--device", serial, "--device", serial],
        vec!["--plan", "--device", spaced.as_str()],
        vec!["--plan", "--device", serial, "--scenario", "unknown"],
        vec!["--plan", "--device", serial, "--min-battery", "101"],
        vec!["--plan", "--device", serial, "--min-battery", "-1"],
        vec!["--plan", "--device", serial, "--min-battery", "abc"],
        vec![
            "--plan",
            "--device",
            serial,
            "--scenario",
            "package_check",
            "--package",
            "com.x;echo",
        ],
    ];
    for args in &cases {
        s.run(args).failed(1, &[serial]);
    }
    assert!(!s.db().exists(), "rejected plan must not create a journal");
}

#[test]
fn invalid_start_and_check_arguments_exit_1_before_adb() {
    let s = Sandbox::new();
    let (a, b) = ("PRIVATE_START_A", "PRIVATE_START_B");
    let (a7, a8, b7, a0, ax) = (
        format!("{a}=7"),
        format!("{a}=8"),
        format!("{b}=7"),
        format!("{a}=0"),
        format!("{a}=abc"),
    );
    let cases: Vec<Vec<&str>> = vec![
        vec!["--start", "--device", a],
        vec!["--start", "--device", a, "--transport", a7.as_str()],
        vec![
            "--start",
            "--device",
            a,
            "--transport",
            a7.as_str(),
            "--confirm",
            b,
        ],
        vec![
            "--start",
            "--device",
            a,
            "--transport",
            b7.as_str(),
            "--confirm",
            a,
        ],
        vec![
            "--start",
            "--device",
            a,
            "--device",
            b,
            "--transport",
            a7.as_str(),
            "--confirm",
            a,
            b,
        ],
        vec![
            "--start",
            "--device",
            a,
            "--device",
            b,
            "--transport",
            a7.as_str(),
            "--transport",
            b7.as_str(),
            "--confirm",
            a,
            b,
        ],
        vec![
            "--start",
            "--device",
            a,
            "--device",
            a,
            "--transport",
            a7.as_str(),
            "--transport",
            a8.as_str(),
            "--confirm",
            a,
            a,
        ],
        vec![
            "--start",
            "--device",
            a,
            "--transport",
            a0.as_str(),
            "--confirm",
            a,
        ],
        vec![
            "--start",
            "--device",
            a,
            "--transport",
            ax.as_str(),
            "--confirm",
            a,
        ],
        vec![
            "--start",
            "--device",
            a,
            "--transport",
            a7.as_str(),
            "--confirm",
            a,
            "--request-id",
            "",
        ],
        vec!["--check", "--device", a, "--transport", a7.as_str()],
        vec![
            "--check",
            "--device",
            a,
            "--transport",
            a7.as_str(),
            "--confirm",
            b,
        ],
    ];
    for args in &cases {
        s.run(args).failed(1, &[a, b]);
    }
    let long = "x".repeat(129);
    s.run(&[
        "--start",
        "--device",
        a,
        "--transport",
        a7.as_str(),
        "--confirm",
        a,
        "--request-id",
        long.as_str(),
    ])
    .failed(1, &[a, b]);
    assert!(
        !s.db().exists(),
        "rejected start/check must not create a journal"
    );
}

#[test]
fn cancel_requires_existing_journal_and_run() {
    let s = Sandbox::new();
    fs::create_dir_all(storage_dir(s.root())).unwrap();
    let db = s.db();
    s.run(&["--cancel", "rust-123-45"]).failed(2, &[]);
    assert!(!db.exists(), "cancel must not create a missing journal");
    enqueue(&Journal::open(&db).unwrap(), "rust-123-45", "DEV_ONE", "7");
    s.run(&["--cancel", "rust-999-99"]).failed(2, &[]);
    assert_eq!(
        Journal::open(&db).unwrap().status("rust-123-45").unwrap(),
        "queued"
    );
}

#[test]
fn cancel_queued_run_reports_accepted_once_and_keeps_other_runs() {
    let s = Sandbox::new();
    fs::create_dir_all(storage_dir(s.root())).unwrap();
    {
        let journal = Journal::open(&s.db()).unwrap();
        enqueue(&journal, "rust-123-45", "DEV_ONE", "7");
        enqueue(&journal, "rust-124-46", "DEV_TWO", "8");
    }
    assert_eq!(
        s.run(&["--cancel", "rust-123-45"]).json(),
        json!({"run_id": "rust-123-45", "cancel_requested": true})
    );
    assert_eq!(
        s.run(&["--cancel", "rust-123-45"]).json(),
        json!({"run_id": "rust-123-45", "cancel_requested": false})
    );
    let journal = Journal::open(&s.db()).unwrap();
    assert_eq!(journal.status("rust-123-45").unwrap(), "cancelled");
    assert!(!journal.cancelled("rust-123-45").unwrap());
    assert_eq!(journal.status("rust-124-46").unwrap(), "queued");
    assert!(!journal.cancelled("rust-124-46").unwrap());
}

#[test]
fn cancel_finished_run_reports_not_requested() {
    let s = Sandbox::new();
    fs::create_dir_all(storage_dir(s.root())).unwrap();
    {
        let journal = Journal::open(&s.db()).unwrap();
        journal
            .begin(
                "rust-200-77",
                &json!({
                    "scenario": "readiness",
                    "version": "1.0.0",
                    "params": {"min_battery": 20},
                    "bindings": single_binding("DEV_DONE", "9"),
                }),
            )
            .unwrap();
        journal
            .record(
                "rust-200-77",
                "DEV_DONE",
                &json!({"status": "succeeded", "safe_retry": true}),
            )
            .unwrap();
        assert_eq!(journal.finish("rust-200-77").unwrap(), "succeeded");
    }
    assert_eq!(
        s.run(&["--cancel", "rust-200-77"]).json(),
        json!({"run_id": "rust-200-77", "cancel_requested": false})
    );
    assert_eq!(
        Journal::open(&s.db())
            .unwrap()
            .status("rust-200-77")
            .unwrap(),
        "succeeded"
    );
}

#[test]
fn active_is_read_only_and_cli_reuses_cancelled_request() {
    let s = Sandbox::new();
    assert_eq!(s.run(&["--active"]).json(), json!({"runs":[]}));
    assert!(!s.db().exists());
    fs::create_dir_all(storage_dir(s.root())).unwrap();
    let db = Journal::open(&s.db()).unwrap();
    let req = json!({"scenario":"readiness","version":"1.0.0","params":{"min_battery":20},"bindings":{"DEV_ONE":"7"},"cli_key":"job-1"});
    db.enqueue("rust-123-45", &req).unwrap();
    let active = s.run(&["--active"]).json();
    assert_eq!(
        active["runs"][0],
        json!({"run_id":"rust-123-45","scenario":"readiness","status":"queued","done":0,"total":1,"cancel_requested":false})
    );
    assert!(!active.to_string().contains("DEV_ONE"));
    assert!(db.cancel("rust-123-45").unwrap());
    assert_eq!(s.run(&["--active"]).json(), json!({"runs":[]}));
    let mut args = [
        "--start",
        "--device",
        "DEV_ONE",
        "--transport",
        "DEV_ONE=7",
        "--request-id",
        "job-1",
        "--confirm",
        "DEV_ONE",
    ];
    assert_eq!(
        s.run(&args).json(),
        json!({"run_id":"rust-123-45","reused":true})
    );
    args[0] = "--check";
    assert_eq!(s.run(&args).json()["status"], "cancelled");
    args[4] = "DEV_ONE=8";
    s.run(&args).failed(3, &["DEV_ONE"]);
    assert!(db.managed_runs().unwrap().is_empty());
}

#[test]
fn cancel_does_not_initialize_an_unrelated_database() {
    let s = Sandbox::new();
    fs::create_dir_all(storage_dir(s.root())).unwrap();
    let db = s.db();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE unrelated(n); INSERT INTO unrelated VALUES(42);")
        .unwrap();
    let bytes = fs::read(&db).unwrap();
    s.run(&["--cancel", "rust-123-45"]).failed(3, &[]);
    assert_eq!(fs::read(&db).unwrap(), bytes);
}
