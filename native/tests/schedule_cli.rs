#![cfg(feature = "eframe")]
use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn preview_schedule_without_adb_or_storage_writes() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("пробный план.json");
    let run = |data: &[u8]| {
        fs::write(&file, data).unwrap();
        let reply = Command::new(env!("CARGO_BIN_EXE_droidhub-core"))
            .current_dir(root.path())
            .env("PATH", root.path())
            .env("HOME", root.path())
            .env("LOCALAPPDATA", root.path())
            .env("XDG_CONFIG_HOME", root.path())
            .arg("--check-schedule")
            .arg(&file)
            .output()
            .unwrap();
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        assert_eq!(fs::read(&file).unwrap(), data);
        for bytes in [&reply.stdout, &reply.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("SERIAL_"))
        }
        reply
    };
    let sample = include_bytes!("../examples/diagnostics.json");
    let ok = run(sample);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let report: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(
        report,
        json!({"ok":true,"jobs":2,"devices":2,"timezone":"Europe/Moscow","poll_seconds":30})
    );
    let mut invalid: Value = serde_json::from_slice(sample).unwrap();
    invalid["schedules"][1]["scenario"] = "settings_check".into();
    assert!(!run(invalid.to_string().as_bytes()).status.success());
    assert!(!run(&vec![b' '; 65537]).status.success());
}
