//! SQLite online backup. Never copy a live journal with a plain file copy.
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OpenFlags,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn available(path: &Path) -> io::Result<()> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        match fs::symlink_metadata(sidecar(path, suffix)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Файл копии или его служебный файл уже существует",
                ))
            }
        }
    }
    Ok(())
}

fn read_only(path: &Path) -> io::Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(io::Error::other)?;
    db.busy_timeout(Duration::from_millis(200))
        .map_err(io::Error::other)?;
    Ok(db)
}

pub(crate) fn schema(db: &Connection) -> rusqlite::Result<()> {
    for (name, fields) in [
        ("runs", "run_id,scenario,status,created_at"),
        ("run_targets", "run_id,device_id,status,result"),
    ] {
        if !db.table_exists(None, name)? {
            return Err(rusqlite::Error::InvalidQuery);
        }
        db.prepare(&format!("SELECT {fields} FROM {name} LIMIT 0"))?;
    }
    Ok(())
}

pub fn snapshot(source: &Path, output: &Path) -> io::Result<serde_json::Value> {
    let ((runs, targets), size) = online(source, output, schema, |copy| {
        schema(copy)?;
        copy.query_row(
            "SELECT (SELECT count(*) FROM runs),(SELECT count(*) FROM run_targets)",
            [],
            |r| Ok((r.get::<_, u64>(0)?, r.get::<_, u64>(1)?)),
        )
    })?;
    Ok(
        serde_json::json!({"ok":true,"runs_count":runs,"run_targets_count":targets,"size_bytes":size}),
    )
}

pub(crate) fn online<T>(
    source: &Path,
    output: &Path,
    validate: impl FnOnce(&Connection) -> rusqlite::Result<()>,
    inspect: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> io::Result<(T, u64)> {
    if !source.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let source = source.canonicalize()?;
    let dir = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let out = dir.join(output.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    let name = out
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_ascii_lowercase();
    if ["-wal", "-shm", "-journal"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    available(&out)?;
    let src = read_only(&source)?;
    validate(&src).map_err(io::Error::other)?;
    let stage = tempfile::tempdir_in(&dir)?;
    let tmp = tempfile::NamedTempFile::new_in(stage.path())?;
    {
        let mut dst = Connection::open(tmp.path()).map_err(io::Error::other)?;
        let deadline = Instant::now() + Duration::from_secs(30);
        {
            let backup = Backup::new(&src, &mut dst).map_err(io::Error::other)?;
            loop {
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                match backup.step(256).map_err(io::Error::other)? {
                    StepResult::Done => break,
                    StepResult::More => {}
                    StepResult::Busy | StepResult::Locked => {
                        thread::sleep(Duration::from_millis(50))
                    }
                    _ => return Err(io::Error::other("Ошибка копирования SQLite")),
                }
            }
        }
        let mode: String = dst
            .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
            .map_err(io::Error::other)?;
        if mode != "delete" {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    drop(src);
    let copy = read_only(tmp.path())?;
    let check: String = copy
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(io::Error::other)?;
    let mode: String = copy
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .map_err(io::Error::other)?;
    if check != "ok" || mode != "delete" {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let result = inspect(&copy).map_err(io::Error::other)?;
    drop(copy);
    tmp.as_file().sync_all()?;
    let size = tmp.as_file().metadata()?.len();
    available(&out)?;
    tmp.persist_noclobber(&out).map_err(|e| e.error)?;
    Ok((result, size))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backup_includes_committed_wal_and_no_uncommitted_rows() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("журнал #1.db");
        let out = dir.path().join("копия.db");
        let db = Connection::open(&source).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
        CREATE TABLE runs(run_id,scenario,status,created_at);
        CREATE TABLE run_targets(run_id,device_id,status,result);
        INSERT INTO runs VALUES('a','readiness','running',1);
        INSERT INTO run_targets VALUES('a','private','queued',NULL);
        BEGIN IMMEDIATE; INSERT INTO runs VALUES('pending','readiness','queued',2);",
        )
        .unwrap();
        let summary = snapshot(&source, &out).unwrap();
        assert_eq!(summary["runs_count"], 1);
        assert_eq!(summary["run_targets_count"], 1);
        assert!(!summary.to_string().contains("private"));
        assert!(!sidecar(&out, "-wal").exists());
        db.execute_batch("ROLLBACK").unwrap();
        assert_eq!(
            db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        assert_eq!(
            read_only(&out)
                .unwrap()
                .query_row("SELECT device_id FROM run_targets", [], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            "private"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(out).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    #[test]
    fn refuses_collisions_and_invalid_sources() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        let out = dir.path().join("out");
        assert!(snapshot(&source, &out).is_err());
        assert!(!source.exists());
        fs::write(&source, b"corrupt").unwrap();
        assert!(snapshot(&source, &out).is_err());
        assert!(!out.exists());
        assert_eq!(
            snapshot(&source, &source).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        for suffix in ["-wal", "-shm", "-journal", ""] {
            let occupied = sidecar(&out, suffix);
            fs::write(&occupied, b"keep").unwrap();
            assert_eq!(
                snapshot(&source, &out).unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
            assert_eq!(fs::read(&occupied).unwrap(), b"keep");
        }
        assert!(snapshot(&source, &sidecar(&source, "-wal")).is_err());
    }
}
