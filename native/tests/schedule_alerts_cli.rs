#![cfg(feature = "eframe")]

use serde_json::{json, Value};
use std::{fs, path::Path, process::Output};

const TOKEN: &str = "000000000:not-a-real-telegram-token";
const CHAT: &str = "not-a-real-telegram-chat";

fn sample() -> Value {
    serde_json::from_slice(include_bytes!("../examples/diagnostics.json")).unwrap()
}

fn schedule(check_hub: Option<Value>, telegram: Option<Value>) -> Value {
    let mut data = sample();
    let monitor = data["watchdog"].as_object_mut().unwrap();
    if let Some(value) = check_hub {
        monitor.insert("check_hub".into(), value);
    }
    if let Some(value) = telegram {
        monitor.insert("telegram".into(), value);
    }
    data
}

fn expected(check_hub: bool, telegram: bool) -> Value {
    let mut report = json!({
        "ok": true,
        "jobs": 2,
        "devices": 2,
        "timezone": "Europe/Moscow",
        "poll_seconds": 30
    });
    if check_hub {
        report["check_hub"] = true.into();
    }
    if telegram {
        report["telegram"] = true.into();
    }
    report
}

fn run(root: &Path, file: &Path, data: &[u8], op: &str) -> Output {
    fs::write(file, data).unwrap();
    let reply = std::process::Command::new(env!("CARGO_BIN_EXE_droidhub-core"))
        .current_dir(root)
        .env("PATH", root)
        .env("HOME", root)
        .env("LOCALAPPDATA", root)
        .env("XDG_CONFIG_HOME", root)
        .env("DROIDHUB_TELEGRAM_BOT_TOKEN", TOKEN)
        .env("DROIDHUB_TELEGRAM_CHAT_ID", CHAT)
        .arg(op)
        .arg(file)
        .output()
        .unwrap();
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    assert_eq!(fs::read(file).unwrap(), data);
    for bytes in [&reply.stdout, &reply.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("SERIAL_"), "serial leak: {text}");
        assert!(
            !text.contains(TOKEN) && !text.contains(CHAT),
            "secret leak: {text}"
        );
    }
    reply
}

fn report(reply: &Output) -> Value {
    assert!(
        reply.status.success(),
        "{}",
        String::from_utf8_lossy(&reply.stderr)
    );
    serde_json::from_slice(&reply.stdout).unwrap()
}

#[test]
fn preview_reports_only_active_alerts() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("расписание.json");
    for (hub, telegram) in [
        (None, None),
        (Some(false), Some(false)),
        (Some(true), None),
        (None, Some(true)),
        (Some(true), Some(true)),
    ] {
        let data = schedule(hub.map(Value::Bool), telegram.map(Value::Bool));
        let reply = run(
            root.path(),
            &file,
            data.to_string().as_bytes(),
            "--check-schedule",
        );
        assert_eq!(
            report(&reply),
            expected(hub == Some(true), telegram == Some(true)),
            "check_hub={hub:?} telegram={telegram:?}"
        );
    }
}

#[test]
fn alerts_outside_watchdog_and_wrong_types_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("конфиг.json");
    let mut top_hub = sample();
    top_hub["check_hub"] = true.into();
    let mut top_telegram = sample();
    top_telegram["telegram"] = true.into();
    let mut top_wrong = sample();
    top_wrong["check_hub"] = "true".into();
    let cases = [
        (
            "watchdog check_hub string",
            schedule(Some(json!("true")), None),
        ),
        ("watchdog telegram number", schedule(None, Some(json!(1)))),
        ("watchdog check_hub null", schedule(Some(Value::Null), None)),
        (
            "watchdog telegram array",
            schedule(None, Some(json!([true]))),
        ),
        ("top-level check_hub", top_hub),
        ("top-level telegram", top_telegram),
        ("top-level wrong type", top_wrong),
    ];
    for (label, value) in cases {
        let reply = run(
            root.path(),
            &file,
            value.to_string().as_bytes(),
            "--check-schedule",
        );
        assert!(!reply.status.success(), "{label}");
    }

    let mut quiet = sample();
    quiet["check_hub"] = false.into();
    quiet["telegram"] = false.into();
    let reply = run(
        root.path(),
        &file,
        quiet.to_string().as_bytes(),
        "--check-schedule",
    );
    assert!(!reply.status.success());
}

#[test]
fn alerts_do_not_bypass_schedule_validation() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("конфиг.json");

    let mut empty = schedule(Some(json!(true)), Some(json!(true)));
    empty["schedules"] = json!([]);
    let mut scenario = schedule(Some(json!(true)), None);
    scenario["schedules"][1]["scenario"] = "settings_check".into();
    let mut duplicate = schedule(Some(json!(true)), None);
    let first = duplicate["schedules"][0]["id"].clone();
    duplicate["schedules"][1]["id"] = first;
    let mut every = schedule(None, Some(json!(true)));
    every["schedules"][0].as_object_mut().unwrap().remove("at");
    every["schedules"][0]["every_seconds"] = 30.into();
    let mut serial = schedule(Some(json!(true)), None);
    serial["schedules"][0]["serial"] = 7.into();
    let mut job_flag = schedule(Some(json!(true)), None);
    job_flag["schedules"][0]["telegram"] = true.into();

    for (label, value) in [
        ("empty schedules", empty),
        ("unknown scenario", scenario),
        ("duplicate id", duplicate),
        ("every_seconds too small", every),
        ("non-string serial", serial),
        ("flag inside job", job_flag),
    ] {
        let reply = run(
            root.path(),
            &file,
            value.to_string().as_bytes(),
            "--check-schedule",
        );
        assert!(!reply.status.success(), "{label}");
    }
}

#[test]
fn watchdog_preview_still_rejects_active_alerts() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("watchdog.json");
    let base = json!({"watchdog":{"devices":["SERIAL_WATCH"]},"poll_seconds":60});
    let quiet = json!({
        "ok": true,
        "device_count": 1,
        "poll_seconds": 60,
        "min_battery": 15,
        "max_temperature": 45
    });

    let reply = run(
        root.path(),
        &file,
        base.to_string().as_bytes(),
        "--check-watchdog",
    );
    assert_eq!(report(&reply), quiet);

    for key in ["check_hub", "telegram"] {
        let mut value = base.clone();
        value["watchdog"][key] = true.into();
        let reply = run(
            root.path(),
            &file,
            value.to_string().as_bytes(),
            "--check-watchdog",
        );
        assert!(!reply.status.success(), "{key}");
    }

    let mut both = base.clone();
    both["watchdog"]["check_hub"] = true.into();
    both["watchdog"]["telegram"] = true.into();
    let reply = run(
        root.path(),
        &file,
        both.to_string().as_bytes(),
        "--check-watchdog",
    );
    assert!(!reply.status.success(), "both flags");

    let mut disabled = base;
    disabled["watchdog"]["check_hub"] = false.into();
    disabled["watchdog"]["telegram"] = false.into();
    let reply = run(
        root.path(),
        &file,
        disabled.to_string().as_bytes(),
        "--check-watchdog",
    );
    assert_eq!(report(&reply), quiet);
}

#[test]
fn offline_connection_failures_are_private_and_leave_storage_empty() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let dir = tempfile::tempdir().unwrap();
    for (flag, stdin, expected) in [
        ("--check-hub", "", 2),
        ("--check-hub-noninteractive", "", 2),
        ("--provision-hub", "PRIVATE invalid token", 1),
        (
            "--provision-telegram",
            r#"{"token":"PRIVATE","chat_id":"bad"}"#,
            1,
        ),
        ("--check-telegram", "", 1),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_droidhub-core"))
            .arg(flag)
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("LOCALAPPDATA", dir.path())
            .env("USERPROFILE", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("DROIDHUB_TELEGRAM_BOT_TOKEN", "PRIVATE invalid")
            .env("DROIDHUB_TELEGRAM_CHAT_ID", "PRIVATE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let reply = child.wait_with_output().unwrap();
        assert_eq!(reply.status.code(), Some(expected), "{flag}");
        assert!(reply.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&reply.stderr).contains("PRIVATE"));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn autonomy_preview_and_hub_only_pass_without_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("autonomy.json");
    let run = |flags: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_droidhub-core"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("LOCALAPPDATA", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("USERPROFILE", dir.path())
            .env("PATH", dir.path())
            .env("DROIDHUB_TELEGRAM_BOT_TOKEN", "INVALID PRIVATE")
            .env("DROIDHUB_TELEGRAM_CHAT_ID", "PRIVATE")
            .args(["--autonomy", "--config"])
            .arg(&path)
            .args(flags)
            .output()
            .unwrap()
    };
    for invalid in [
        r#"{}"#,
        r#"{"schedules":[]}"#,
        r#"{"watchdog":{"telegram":true}}"#,
        r#"{"watchdog":{"check_hub":true},"schedules":null}"#,
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(!run(&["--validate"]).status.success());
    }
    fs::write(&path, r#"{"watchdog":{"devices":["SERIAL_PRIVATE"]}}"#).unwrap();
    let parsed = report(&run(&["--skip-saved-plans", "--validate", "--once"]));
    assert_eq!(parsed["devices"], 1);
    assert_eq!(parsed["jobs"], 0);
    assert!(!parsed.to_string().contains("PRIVATE"));
    for flags in [
        &["--validate", "--validate"],
        &["--once", "--once"],
        &["--state", "bad"],
        &["--config", "bad"],
    ] {
        assert!(!run(flags).status.success());
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    fs::write(&path, r#"{"watchdog":{"check_hub":true,"telegram":true}}"#).unwrap();
    let first = report(&run(&["--once"]));
    assert_eq!(first["hub"], "HUB_UNAVAILABLE");
    assert_eq!(first["telegram"], "failed");
    assert!(!first.to_string().contains("PRIVATE"));
    assert_eq!(report(&run(&["--once"]))["telegram"], "cooldown");
}

#[test]
fn desktop_maintenance_uses_the_same_offline_parser_without_gui() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("autonomy.json");
    fs::write(&config, include_bytes!("../examples/diagnostics.json")).unwrap();
    for exe in [
        env!("CARGO_BIN_EXE_droidhub-core"),
        env!("CARGO_BIN_EXE_droidhub"),
    ] {
        let reply = std::process::Command::new(exe)
            .current_dir(dir.path())
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env("HOME", dir.path())
            .env("LOCALAPPDATA", dir.path())
            .env("USERPROFILE", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("PATH", dir.path())
            .args(["--autonomy", "--validate", "--config"])
            .arg(&config)
            .output()
            .unwrap();
        assert_eq!(report(&reply), expected(false, false));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
