use serde_json::{json, Value};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

const FORMAT: &str = "droidhub.inventory.v1";
const TTL: u64 = 10;

fn now() -> io::Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs())
}

fn publish(
    path: &Path,
    demo: bool,
    generation: u64,
    result: io::Result<Vec<Value>>,
) -> io::Result<()> {
    let (devices, error) = match result {
        Ok(rows) => (rows, None),
        Err(e) => (vec![], Some(e.kind().to_string())),
    };
    let snapshot = json!({"format":FORMAT,"demo":demo,"generation":generation,
        "timestamp":now()?,"devices":devices,"error":error});
    let mut tmp = NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    serde_json::to_writer(&mut tmp, &snapshot)?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn load(path: &Path, demo: bool) -> io::Result<Value> {
    let file = File::open(path)?;
    const LIMIT: u64 = 8 * 1024 * 1024;
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut raw = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let data: Value = serde_json::from_slice(&raw)?;
    if data["format"] != FORMAT || data["demo"] != demo {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unknown snapshot or mode mismatch",
        ));
    }
    Ok(data)
}

pub fn read(path: &Path, demo: bool) -> io::Result<Value> {
    let ensure_running = || {
        if running(path)? {
            Ok(())
        } else {
            Err(io::Error::other(
                "Монитор остановлен. Список устройств недоступен.",
            ))
        }
    };
    ensure_running()?;
    let devices = read_snapshot(path, demo)?;
    ensure_running()?;
    Ok(devices)
}

fn read_snapshot(path: &Path, demo: bool) -> io::Result<Value> {
    let mut data = load(path, demo)?;
    let timestamp = data["timestamp"]
        .as_u64()
        .ok_or(io::ErrorKind::InvalidData)?;
    if !matches!(now()?.checked_sub(timestamp), Some(0..=TTL)) {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "Stale snapshot"));
    }
    if !data["error"].is_null() || !data["devices"].is_array() {
        return Err(io::Error::other("Inventory unavailable"));
    }
    Ok(data["devices"].take())
}

fn sidecar(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

pub(crate) fn control(path: &Path, suffix: &str) -> io::Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(sidecar(path, suffix))
}

pub(crate) fn locked(file: &File) -> io::Result<bool> {
    match file.try_lock_shared() {
        Ok(()) => {
            file.unlock()?;
            Ok(false)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

pub fn running(path: &Path) -> io::Result<bool> {
    match File::open(sidecar(path, ".lock")) {
        Ok(lock) => locked(&lock),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Hold a stop request until the monitor has cleared its last inventory and
/// released the writer lock. No persistent stop flag survives a client crash.
pub fn stop(path: &Path, demo: bool) -> io::Result<()> {
    if !running(path)? {
        return Ok(());
    }
    load(path, demo)?;
    let stop = control(path, ".stop")?;
    stop.try_lock().map_err(io::Error::other)?;
    let until = std::time::Instant::now() + Duration::from_secs(15);
    while running(path)? {
        if std::time::Instant::now() >= until {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub fn run(path: &Path, demo: bool) -> io::Result<()> {
    run_until(path, demo, || Ok(()), || false)
}

pub fn run_until(
    path: &Path,
    demo: bool,
    ready: impl FnOnce() -> io::Result<()>,
    cancelled: impl Fn() -> bool,
) -> io::Result<()> {
    // Separate writer exclusion from liveness. A new process must invalidate
    // a crashed writer's snapshot before it advertises itself as running.
    let writer = control(path, ".writer")?;
    writer.try_lock().map_err(io::Error::other)?;
    let lock = control(path, ".lock")?;
    if locked(&lock)? {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    let stop = control(path, ".stop")?;
    if locked(&stop)? {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    if path.try_exists()? {
        load(path, demo)?;
    }
    // A restart must not present the previous process's inventory as current.
    publish(path, demo, 0, Err(io::ErrorKind::WouldBlock.into()))?;
    lock.try_lock().map_err(io::Error::other)?;
    ready()?;
    let stopping = || -> io::Result<bool> { Ok(cancelled() || locked(&stop)?) };
    for generation in 1u64.. {
        if stopping()? {
            return publish(
                path,
                demo,
                generation,
                Err(io::ErrorKind::Interrupted.into()),
            );
        }
        let result = super::scan(demo);
        if !stopping()? {
            publish(path, demo, generation, result)?;
            for _ in 0..20 {
                thread::sleep(Duration::from_millis(100));
                if stopping()? {
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn outage_clears_inventory_until_recovery() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("park");
        publish(&path, false, 1, Ok(vec![json!("A")]))?;
        assert!(read(&path, false).is_err());
        let writer = control(&path, ".lock")?;
        writer.try_lock().map_err(io::Error::other)?;
        assert_eq!(read(&path, false)?, json!(["A"]));
        publish(
            &path,
            false,
            2,
            Err(io::ErrorKind::ConnectionRefused.into()),
        )?;
        assert!(read(&path, false).is_err());
        assert_eq!(load(&path, false)?["devices"], json!([]));
        publish(&path, false, 3, Ok(vec![]))?;
        assert_eq!(read(&path, false)?, json!([]));
        for timestamp in [now()? - TTL - 1, now()? + 60] {
            let mut data = load(&path, false)?;
            data["timestamp"] = json!(timestamp);
            std::fs::write(&path, data.to_string())?;
            assert!(read(&path, false).is_err());
        }
        Ok(())
    }
}

#[test]
fn service_stop_clears_inventory_and_releases_writer() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("service.json");
    let ready = AtomicBool::new(false);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    run_until(
        &path,
        true,
        || {
            assert!(running(&path)?);
            assert!(read(&path, true).is_err());
            ready.store(true, Ordering::Release);
            Ok(())
        },
        || {
            assert!(ready.load(Ordering::Acquire));
            assert!(std::time::Instant::now() < deadline);
            read(&path, true).is_ok()
        },
    )
    .unwrap();
    assert!(!running(&path).unwrap());
    assert_eq!(load(&path, true).unwrap()["devices"], json!([]));
    assert!(read(&path, true).is_err());
}
