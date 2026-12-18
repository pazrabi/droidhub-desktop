use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{self, Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const BIN: &str = env!("CARGO_BIN_EXE_droidhub-core");
const WAIT_TIMEOUT: Duration = Duration::from_secs(8);
const DUPLICATE_TIMEOUT: Duration = Duration::from_secs(3);

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TestGuard {
    dir: PathBuf,
    children: Vec<Child>,
}

impl TestGuard {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock before unix epoch")
            .as_nanos();
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "droidhub-core-monitor-test-{}-{nanos}-{seq}",
            process::id()
        ));
        fs::create_dir(&dir).expect("create unique temporary directory");
        Self {
            dir,
            children: Vec::new(),
        }
    }

    fn snapshot_path(&self) -> PathBuf {
        self.dir.join("snapshot.json")
    }

    fn spawn_monitor(&mut self, path: &Path) -> usize {
        let child = Command::new(BIN)
            .arg("--monitor")
            .arg(path)
            .arg("--demo")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn monitor process");
        self.children.push(child);
        self.children.len() - 1
    }
}

impl Drop for TestGuard {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn read_json(path: &Path) -> Option<Value> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn wait_for_state(
    path: &Path,
    timeout: Duration,
    description: &str,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(state) = read_json(path) {
            if predicate(&state) {
                return state;
            }
        }
        if Instant::now() >= deadline {
            let contents =
                fs::read_to_string(path).unwrap_or_else(|err| format!("<unreadable: {err}>"));
            panic!(
                "timed out after {timeout:?} waiting for {description}; snapshot file contained: {contents}"
            );
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn run_snapshot(path: &Path, demo: bool) -> process::Output {
    let mut command = Command::new(BIN);
    command.arg("--snapshot").arg(path);
    if demo {
        command.arg("--demo");
    }
    command.output().expect("run snapshot client")
}

fn wait_for_exit(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("poll monitor process") {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn monitor_writes_snapshots_keeps_running_and_rejects_duplicate_instance() {
    let mut guard = TestGuard::new();
    let path = guard.snapshot_path();

    let first_monitor = guard.spawn_monitor(&path);

    let first = wait_for_state(
        &path,
        WAIT_TIMEOUT,
        "initial generation 1 snapshot",
        |state| state.get("generation").and_then(Value::as_u64) == Some(1),
    );
    assert_eq!(first.get("generation").and_then(Value::as_u64), Some(1));
    assert_eq!(first.get("demo").and_then(Value::as_bool), Some(true));
    let first_devices = first
        .get("devices")
        .and_then(Value::as_array)
        .expect("monitor snapshot devices must be an array");
    assert_eq!(
        first_devices.len(),
        5,
        "demo snapshot must contain 5 devices"
    );

    let snapshot = run_snapshot(&path, true);
    assert!(
        snapshot.status.success(),
        "--snapshot PATH --demo failed: status={:?}, stderr={}",
        snapshot.status,
        String::from_utf8_lossy(&snapshot.stderr)
    );
    let printed: Value = serde_json::from_slice(&snapshot.stdout).unwrap_or_else(|err| {
        panic!(
            "snapshot stdout is not valid JSON: {err}; stdout={}",
            String::from_utf8_lossy(&snapshot.stdout)
        )
    });
    let printed_devices = printed
        .as_array()
        .expect("snapshot output must be a JSON array");
    assert_eq!(printed_devices.len(), 5, "snapshot must print 5 devices");
    assert_eq!(&printed, &first["devices"]);

    let without_demo = run_snapshot(&path, false);
    assert!(
        !without_demo.status.success(),
        "--snapshot PATH without --demo unexpectedly succeeded"
    );

    let increased = wait_for_state(&path, WAIT_TIMEOUT, "generation increase", |state| {
        state
            .get("generation")
            .and_then(Value::as_u64)
            .is_some_and(|generation| generation > 1)
    });
    let increased_generation = increased
        .get("generation")
        .and_then(Value::as_u64)
        .expect("increased generation must be an integer");
    assert!(increased_generation > 1);
    assert_eq!(increased.get("demo").and_then(Value::as_bool), Some(true));
    assert_eq!(
        increased
            .get("devices")
            .and_then(Value::as_array)
            .expect("monitor snapshot devices must be an array")
            .len(),
        5
    );

    let second_snapshot = run_snapshot(&path, true);
    assert!(
        second_snapshot.status.success(),
        "second --snapshot PATH --demo failed: status={:?}, stderr={}",
        second_snapshot.status,
        String::from_utf8_lossy(&second_snapshot.stderr)
    );
    let second_printed: Value =
        serde_json::from_slice(&second_snapshot.stdout).unwrap_or_else(|err| {
            panic!(
                "second snapshot stdout is not valid JSON: {err}; stdout={}",
                String::from_utf8_lossy(&second_snapshot.stdout)
            )
        });
    assert_eq!(
        second_printed
            .as_array()
            .expect("second snapshot output must be a JSON array")
            .len(),
        5
    );
    assert_eq!(second_printed, increased["devices"]);

    assert!(
        guard.children[first_monitor]
            .try_wait()
            .expect("check first monitor")
            .is_none(),
        "first monitor exited before duplicate-instance check"
    );

    let duplicate_monitor = guard.spawn_monitor(&path);
    match wait_for_exit(&mut guard.children[duplicate_monitor], DUPLICATE_TIMEOUT) {
        Some(status) => assert!(
            !status.success(),
            "second --monitor on the same path unexpectedly succeeded"
        ),
        None => {
            let _ = guard.children[duplicate_monitor].kill();
            let _ = guard.children[duplicate_monitor].wait();
            panic!("second --monitor on the same path did not exit within 3 seconds");
        }
    }
}

#[test]
fn cooperative_stop_invalidates_snapshot_and_allows_restart() {
    let mut guard = TestGuard::new();
    let path = guard.snapshot_path();
    let status = || {
        let out = Command::new(BIN)
            .arg("--monitor-status")
            .arg(&path)
            .arg("--demo")
            .output()
            .unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(status()["running"], false);
    assert!(!path.exists());
    for _ in 0..2 {
        let i = guard.spawn_monitor(&path);
        wait_for_state(&path, WAIT_TIMEOUT, "available", |s| {
            s["error"].is_null() && s["generation"] == 1
        });
        assert_eq!(
            status(),
            serde_json::json!({"running":true,"available":true})
        );
        assert!(!Command::new(BIN)
            .arg("--stop-monitor")
            .arg(&path)
            .output()
            .unwrap()
            .status
            .success());
        assert_eq!(status()["running"], true);
        assert!(Command::new(BIN)
            .arg("--stop-monitor")
            .arg(&path)
            .arg("--demo")
            .output()
            .unwrap()
            .status
            .success());
        assert!(wait_for_exit(&mut guard.children[i], DUPLICATE_TIMEOUT)
            .unwrap()
            .success());
        assert_eq!(
            status(),
            serde_json::json!({"running":false,"available":false})
        );
        assert_eq!(read_json(&path).unwrap()["devices"], serde_json::json!([]));
        assert!(!run_snapshot(&path, true).status.success());
    }
}

#[test]
fn crash_rejects_fresh_inventory_even_before_ttl_and_allows_restart() {
    let mut guard = TestGuard::new();
    let path = guard.snapshot_path();
    let first = guard.spawn_monitor(&path);
    wait_for_state(&path, WAIT_TIMEOUT, "ready", |s| {
        s["generation"] == 1 && s["error"].is_null()
    });
    let bytes = fs::read(&path).unwrap();
    guard.children[first].kill().unwrap();
    guard.children[first].wait().unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let response = run_snapshot(&path, true);
    assert!(!response.status.success());
    assert!(response.stdout.is_empty());
    guard.spawn_monitor(&path);
    wait_for_state(&path, WAIT_TIMEOUT, "new generation", |s| {
        s["generation"] == 2 && s["error"].is_null()
    });
    assert!(run_snapshot(&path, true).status.success());
}
