#![cfg(feature = "eframe")]
use serde_json::Value;
use std::{
    fs,
    process::{Command, Output},
    time::{Duration, Instant},
};
struct Profile(tempfile::TempDir);
impl Profile {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn run(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_droidhub-core"), args)
            .output()
            .unwrap()
    }
    fn command(&self, exe: &str, args: &[&str]) -> Command {
        let dir = self.0.path();
        let mut cmd = Command::new(exe);
        cmd.current_dir(dir)
            .args(args)
            .env("HOME", dir)
            .env("LOCALAPPDATA", dir)
            .env("USERPROFILE", dir)
            .env("XDG_CONFIG_HOME", dir)
            .env("PATH", dir)
            .env("DROIDHUB_TELEGRAM_BOT_TOKEN", "INVALID PRIVATE")
            .env("DROIDHUB_TELEGRAM_CHAT_ID", "INVALID PRIVATE");
        cmd
    }
    fn json(&self, args: &[&str]) -> Value {
        let reply = self.run(args);
        assert!(
            reply.status.success(),
            "{}",
            String::from_utf8_lossy(&reply.stderr)
        );
        assert!(!String::from_utf8_lossy(&reply.stdout).contains("PRIVATE"));
        serde_json::from_slice(&reply.stdout).unwrap()
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        let _ = self.run(&["--stop-schedule"]);
    }
}

#[test]
fn detached_hub_only_worker_survives_launcher_and_stops_cooperatively() {
    let p = Profile::new();
    let name = "план PRIVATE.json";
    let path = p.0.path().join(name);
    assert_eq!(p.json(&["--schedule-status"])["running"], false);
    assert_eq!(fs::read_dir(p.0.path()).unwrap().count(), 0);
    fs::write(
        &path,
        br#"{"poll_seconds":120,"watchdog":{"check_hub":true}}"#,
    )
    .unwrap();
    let start = ["--background-schedule", name];
    assert_eq!(p.json(&start)["running"], true);
    assert!(!p.run(&start).status.success());
    assert!(!p
        .run(&["--autonomy", "--config", name, "--once"])
        .status
        .success());
    fs::remove_file(&path).unwrap();
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        let s = p.json(&["--schedule-status"]);
        assert_eq!(s["running"], true);
        assert!(s.get("generation").is_none());
        assert!(s.get("plan_stamp").is_none());
        if !s["latest"].is_null() {
            assert_eq!(s["latest"]["hub"], "HUB_UNAVAILABLE");
            assert_eq!(s["latest"]["jobs"], serde_json::json!([]));
            assert_eq!(s["devices"], 0);
            break;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(60));
    }
    let now = Instant::now();
    assert_eq!(p.json(&["--stop-schedule"])["running"], false);
    assert!(now.elapsed() < Duration::from_secs(6));
    assert_eq!(p.json(&["--stop-schedule"])["running"], false);
    fs::write(&path, br#"{"watchdog":{"check_hub":true}}"#).unwrap();
    assert_eq!(p.json(&start)["running"], true);
    assert_eq!(p.json(&["--stop-schedule"])["running"], false);
}
#[test]
fn invalid_background_commands_do_not_start_or_create_storage() {
    let p = Profile::new();
    let file = p.0.path().join("bad");
    fs::write(&file, b"{}").unwrap();
    for args in [
        vec!["--background-schedule"],
        vec!["--background-schedule", "bad"],
        vec!["--background-schedule", "bad", "--demo"],
        vec!["--schedule-status", "extra"],
        vec!["--stop-schedule", "extra"],
        vec!["--schedule-worker"],
    ] {
        assert!(!p.run(&args).status.success(), "{args:?}");
    }
    assert_eq!(p.json(&["--schedule-status"])["running"], false);
    assert_eq!(fs::read_dir(p.0.path()).unwrap().count(), 1);
}

#[test]
fn desktop_and_core_compete_for_one_background_slot() {
    let p = Profile::new();
    fs::write(
        p.0.path().join("plan.json"),
        br#"{"watchdog":{"check_hub":true}}"#,
    )
    .unwrap();
    let args = ["--background-schedule", "plan.json"];
    let gate = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let start = |exe| {
            gate.wait();
            p.command(exe, &args).output().unwrap().status.success()
        };
        let desktop = scope.spawn(move || start(env!("CARGO_BIN_EXE_droidhub")));
        let core = start(env!("CARGO_BIN_EXE_droidhub-core"));
        assert_ne!(desktop.join().unwrap(), core);
    });
    assert_eq!(p.json(&["--schedule-status"])["running"], true);
    assert_eq!(p.json(&["--stop-schedule"])["running"], false);
}

#[test]
fn crash_releases_locks_and_orphan_snapshot_is_ignored() {
    use std::{io::Write, process::Stdio};
    struct Worker(std::process::Child);
    impl Drop for Worker {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let p = Profile::new();
    let raw = br#"{"poll_seconds":120,"watchdog":{"check_hub":true}}"#;
    let mut worker = Worker(
        p.command(env!("CARGO_BIN_EXE_droidhub"), &["--schedule-worker"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    {
        let mut pipe = worker.0.stdin.take().unwrap();
        pipe.write_all(&[1; 16]).unwrap();
        pipe.write_all(raw).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if p.json(&["--schedule-status"])["poll_seconds"] == 120 {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(worker);
    assert_eq!(
        p.json(&["--schedule-status"]),
        serde_json::json!({"running":false})
    );
    fs::write(
        p.0.path().join("new.json"),
        br#"{"poll_seconds":15,"watchdog":{"check_hub":true}}"#,
    )
    .unwrap();
    let status = p.json(&["--background-schedule", "new.json"]);
    assert_eq!(status["poll_seconds"], 15);
    assert_eq!(status["running"], true);
    assert_eq!(p.json(&["--stop-schedule"])["running"], false);
}
