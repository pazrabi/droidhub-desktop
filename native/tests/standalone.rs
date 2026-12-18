use std::process::Command;

#[test]
fn demo_runs_from_empty_directory_without_external_commands() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_droidhub-core"))
        .current_dir(dir.path())
        .env("PATH", dir.path())
        .arg("--demo")
        .output()
        .unwrap();
    assert!(output.status.success());
    let rows: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(rows
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["status"] == "ready"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[cfg(feature = "eframe")]
#[test]
fn login_skips_duplicate_window_before_gui_or_adb_initialization() {
    use std::{
        fs,
        time::{Duration, Instant},
    };
    let home = tempfile::tempdir().unwrap();
    let dir = if cfg!(target_os = "macos") {
        home.path()
            .join("Library/Application Support")
            .join(if cfg!(feature = "mac-lab") {
                "DroidHub Rust Lab"
            } else {
                "DroidHub"
            })
    } else {
        home.path().join("DroidHub")
    };
    fs::create_dir_all(&dir).unwrap();
    let lock = fs::File::create(dir.join("native-window.lock")).unwrap();
    lock.try_lock().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_droidhub"))
        .env("HOME", home.path())
        .env("LOCALAPPDATA", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .arg("--login")
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = child.try_wait().unwrap() {
            assert!(result.success());
            break;
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("duplicate login launch did not exit");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
}

#[cfg(feature = "eframe")]
#[test]
fn backup_command_works_without_python_and_refuses_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("journal.sqlite3");
    let dest = dir.path().join("копия.sqlite3");
    let _journal = droidhub_core::journal::Journal::open(&source).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_droidhub-core"));
    cmd.env("PATH", dir.path())
        .arg("--backup-journal")
        .arg(source)
        .arg(&dest);
    let output = cmd.output().unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["runs_count"], 0);
    let before = std::fs::read(&dest).unwrap();
    assert!(!cmd.output().unwrap().status.success());
    assert_eq!(before, std::fs::read(dest).unwrap());
}

#[test]
fn offline_hotplug_commands_preserve_existing_log() {
    use std::{io::Write, process::Stdio};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("тест.jsonl");
    let command = |mode: &str| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_droidhub-core"));
        c.env("PATH", dir.path()).arg(mode).arg(&path);
        c
    };
    let mut child = command("--record-hotplug")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"1 reconnect marker\n1 reconnect park\n1 reconnect adb\nquit\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
    let bytes = std::fs::read(&path).unwrap();
    assert!(!command("--record-hotplug")
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let output = command("--hotplug-report").output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["transitions"]["reconnect"]["valid_count"], 1);
    assert_eq!(report["status"], "INSUFFICIENT_DATA");
}

#[cfg(feature = "eframe")]
#[test]
fn rehearsal_offline_matches_journal_and_never_qualifies_as_real() {
    let d = tempfile::tempdir().unwrap();
    let out = d.path().join("rehearsal");
    let cmd = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_droidhub-core"));
        cmd.env("PATH", d.path());
        cmd
    };
    let run = || {
        cmd()
            .arg("--rehearse-pilot")
            .arg(&out)
            .arg("2")
            .output()
            .unwrap()
    };
    let result = run();
    assert!(result.status.success(), "{:?}", result.stderr);
    let v: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(v["status"], "pass");
    assert_eq!(v["hardware_evidence"], false);
    assert_eq!(v["soak_report"]["runs"]["partial_runs"], 4);
    assert_eq!(v["soak_report"]["input_completeness"]["records_count"], 637);
    assert_eq!(v["sqlite_audit"]["counts"]["snapshot"]["total"], 110);
    assert!(!run().status.success());
    let path = out.join("synthetic_pilot.jsonl");
    assert!(!cmd()
        .arg("--soak-report")
        .arg(&path)
        .arg("--strict")
        .output()
        .unwrap()
        .status
        .success());
    assert!(cmd()
        .arg("--audit-pilot")
        .arg(&path)
        .arg(out.join("synthetic_runs.sqlite3"))
        .output()
        .unwrap()
        .status
        .success());
}

#[cfg(feature = "eframe")]
#[test]
fn recorder_rejects_mixed_modes_before_opening_a_window() {
    use std::{io::Write, process::Stdio};
    for (demo, selection) in [
        (true, r#"[["PRIVATE","1"]]"#),
        (false, "[]"),
        (false, r#"[["PRIVATE","1"],["PRIVATE","2"]]"#),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_droidhub-core"));
        cmd.current_dir(dir.path()).args([
            "--record-selected",
            "out",
            "5",
            if demo { "0" } else { "1" },
        ]);
        if demo {
            cmd.arg("--demo");
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(selection.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("PRIVATE"));
        assert!(!dir.path().join("out").exists());
    }
}

#[cfg(feature = "eframe")]
#[test]
#[ignore = "requires a desktop session, e.g. xvfb-run on Linux"]
fn demo_window_finishes_and_saves_report() {
    use std::{io::Write, process::Stdio};
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_droidhub-core"))
        .current_dir(dir.path())
        .env("PATH", dir.path())
        .env("HOME", dir.path())
        .env("LOCALAPPDATA", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .args(["--record-selected", "out", "5", "0", "--demo"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"[]").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["recording_ok"], true);
    assert_eq!(report["synthetic"], true);
    assert_eq!(report["remaining_children"], 0);
    assert_eq!(report["runs_started"], 0);
    assert_eq!(report["soak_report"]["status"], "incomplete");
    let out = dir.path().join("out");
    assert!(!out.join("runs.sqlite3").exists());
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("report.json")).unwrap()).unwrap();
    assert_eq!(saved, report);
}

#[cfg(feature = "eframe")]
#[test]
fn watchdog_validation_is_offline_and_private() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config");
    let run = |text: &str| {
        std::fs::write(&path, text).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_droidhub-core"))
            .arg("--check-watchdog")
            .arg(&path)
            .env("PATH", dir.path())
            .output()
            .unwrap();
        for bytes in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains("PRIVATE"));
        }
        output
    };
    let valid = run(r#"{"watchdog":{"devices":["PRIVATE"]}}"#);
    assert!(valid.status.success());
    let report: serde_json::Value = serde_json::from_slice(&valid.stdout).unwrap();
    assert_eq!(report["device_count"], 1);
    assert_eq!(report["min_battery"], 15);
    assert!(
        !run(r#"{"watchdog":{"devices":["PRIVATE"],"telegram":true}}"#)
            .status
            .success()
    );
    assert!(
        !run(r#"{"watchdog":{"devices":["PRIVATE"]},"schedules":[{}]}"#)
            .status
            .success()
    );
    assert!(!run(&" ".repeat(65537)).status.success());
}
