//! Joint USB input ownership and durable command journal.
//!
//! This ports the on-disk protocol of `desktop/device_input.py` and
//! `desktop/input_journal.py`: locks live in the `device-input` directory,
//! while the SQLite journal is the sibling `usb-input.sqlite3` file. Device
//! commands themselves are never executed here.

use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_INPUT_OWNERS: usize = 20;
const SQLITE_TIMEOUT: Duration = Duration::from_millis(1500);
const ERR_BUSY: &str = "Телефон уже управляется другим действием.";
const ERR_LIMIT: &str = "Достигнут предел одновременного управления телефонами.";
const ERR_JOURNAL: &str = "Не удалось проверить журнал команд USB.";
const ERR_PENDING: &str = "Исход команды USB неизвестен. Сначала сверьте состояние телефона.";
const ERR_CHANGED: &str = "Запись о команде USB уже изменилась.";
const ERR_ACTION: &str = "Invalid USB input action";
const ERR_OUTCOME: &str = "Invalid USB input outcome";

const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS input_commands (
    id TEXT PRIMARY KEY, target TEXT NOT NULL, action TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('unknown','confirmed','not_sent','reconciled')),
    created INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS one_pending_per_target
ON input_commands(target) WHERE status = 'unknown';
"#;

/// Exclusive, process-scoped ownership of one phone's USB input.
///
/// The per-serial lock and one of twenty global slot locks are held until the
/// lease is dropped.
pub struct Lease {
    directory: PathBuf,
    db_path: PathBuf,
    identity: String,
    begun: Mutex<HashMap<String, String>>,
    _locks: Vec<File>,
}

impl Lease {
    /// Record a new pending command for this phone and return its intent id.
    pub fn begin(&self, action: &str) -> Result<String, String> {
        if !valid_action(action) {
            return Err(ERR_ACTION.to_string());
        }
        let id = uuid4_hex()?;
        let mut conn = self.open_write()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(journal_error)?;
        tx.execute(
            "INSERT INTO input_commands VALUES (?1, ?2, ?3, 'unknown', ?4)",
            params![id, self.identity, action, now_ns()],
        )
        .map_err(journal_error)?;
        tx.commit().map_err(journal_error)?;
        self.begun
            .lock()
            .map_err(|_| ERR_JOURNAL.to_string())?
            .insert(id.clone(), action.to_string());
        Ok(id)
    }

    /// Record the outcome of a command previously begun through this lease.
    pub fn finish(&self, id: &str, status: &str) -> Result<(), String> {
        if !matches!(status, "confirmed" | "not_sent" | "reconciled") {
            return Err(ERR_OUTCOME.to_string());
        }
        let action = self
            .begun
            .lock()
            .map_err(|_| ERR_JOURNAL.to_string())?
            .get(id)
            .cloned()
            .ok_or_else(|| ERR_CHANGED.to_string())?;
        let mut conn = self.open_write()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(journal_error)?;
        let changed = tx
            .execute(
                "UPDATE input_commands SET status = ?1 WHERE id = ?2 AND target = ?3
                 AND action = ?4 AND status = 'unknown'",
                params![status, id, self.identity, action],
            )
            .map_err(journal_error)?;
        if changed != 1 {
            return Err(ERR_CHANGED.to_string());
        }
        tx.commit().map_err(journal_error)?;
        self.begun
            .lock()
            .map_err(|_| ERR_JOURNAL.to_string())?
            .remove(id);
        Ok(())
    }

    fn open_write(&self) -> Result<Connection, String> {
        ensure_dir(&self.directory).map_err(|_| ERR_JOURNAL.to_string())?;
        ensure_db_file(&self.db_path).map_err(|_| ERR_JOURNAL.to_string())?;
        let conn = Connection::open_with_flags(&self.db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(journal_error)?;
        conn.busy_timeout(SQLITE_TIMEOUT).map_err(journal_error)?;
        conn.execute_batch(DDL).map_err(journal_error)?;
        Ok(conn)
    }
}

/// Claim exclusive input ownership for `serial` in the `device-input` directory.
///
/// Fails closed when the journal contains an unresolved (`unknown`) command
/// for this serial; there is no override parameter.
pub fn claim(directory: &Path, serial: &str) -> Result<Lease, String> {
    let lease = acquire(directory, serial)?;
    if pending_at(&lease.db_path, &lease.identity)?.is_some() {
        return Err(ERR_PENDING.into());
    }
    Ok(lease)
}

pub fn pending(directory: &Path, serial: &str) -> Result<Option<(String, String)>, String> {
    pending_at(&journal_path(directory), &identity(serial))
}

/// Only after the operator has checked the result on this exact device.
pub fn reconcile_usb(
    directory: &Path,
    serial: &str,
    transport: &str,
    expected: &(String, String),
) -> Result<(), String> {
    if !crate::pilot_usb::local(serial) || crate::pilot_usb::valid_transport(transport).is_none() {
        return Err(ERR_CHANGED.into());
    }
    reconcile_checked(directory, serial, expected, || {
        let session = crate::usb::Session::open().map_err(|_| "Нет соединения с ADB")?;
        let device = crate::usb::Device::new(serial, transport);
        device
            .read("transport", &serde_json::Value::Null)
            .map_err(|_| "Не удалось подтвердить телефон по USB")?;
        session
            .check()
            .map_err(|_| "Подключение изменилось. Повторите сверку".into())
    })
}

// Each recovery path may finish only its own previously journalled action.
pub(crate) fn claim_settings(
    directory: &Path,
    serial: &str,
) -> Result<(Lease, Option<String>), &'static str> {
    claim_pending(directory, serial, "open_settings")
}

pub(crate) fn claim_dns(
    directory: &Path,
    serial: &str,
) -> Result<(Lease, Option<String>), &'static str> {
    claim_pending(directory, serial, "private_dns_off")
}

pub(crate) fn claim_proxy(
    directory: &Path,
    serial: &str,
) -> Result<(Lease, Option<String>), &'static str> {
    claim_pending(directory, serial, "http_proxy")
}

fn claim_pending(
    directory: &Path,
    serial: &str,
    allowed: &str,
) -> Result<(Lease, Option<String>), &'static str> {
    let lease = acquire(directory, serial).map_err(|_| "INPUT_BUSY_OR_PENDING")?;
    let item = pending_at(&lease.db_path, &lease.identity).map_err(|_| "INPUT_JOURNAL_FAILED")?;
    let Some((id, action)) = item else {
        return Ok((lease, None));
    };
    if action != allowed {
        return Err("INPUT_BUSY_OR_PENDING");
    }
    lease
        .begun
        .lock()
        .map_err(|_| "INPUT_JOURNAL_FAILED")?
        .insert(id.clone(), action);
    Ok((lease, Some(id)))
}

fn reconcile_checked(
    directory: &Path,
    serial: &str,
    expected: &(String, String),
    check: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let lease = acquire(directory, serial)?;
    if pending_at(&lease.db_path, &lease.identity)?.as_ref() != Some(expected) {
        return Err(ERR_CHANGED.into());
    }
    check()?;
    lease
        .begun
        .lock()
        .map_err(|_| ERR_JOURNAL.to_string())?
        .insert(expected.0.clone(), expected.1.clone());
    lease.finish(&expected.0, "reconciled")
}

fn acquire(directory: &Path, serial: &str) -> Result<Lease, String> {
    ensure_dir(directory).map_err(|_| ERR_JOURNAL.to_string())?;
    let identity = identity(serial);

    let serial_lock =
        open_lock(&directory.join(format!("usb-{identity}.lock"))).map_err(journal_error)?;
    serial_lock.try_lock().map_err(|_| ERR_BUSY.to_string())?;
    let mut locks = vec![serial_lock];

    let mut slot_lock = None;
    for slot in 0..MAX_INPUT_OWNERS {
        let file = open_lock(&directory.join(format!("slot-{slot}.lock")))
            .map_err(|_| ERR_JOURNAL.to_string())?;
        if file.try_lock().is_ok() {
            slot_lock = Some(file);
            break;
        }
    }
    let slot_lock = slot_lock.ok_or_else(|| ERR_LIMIT.to_string())?;
    locks.push(slot_lock);

    let db_path = journal_path(directory);

    Ok(Lease {
        directory: directory.to_path_buf(),
        db_path,
        identity,
        begun: Mutex::new(HashMap::new()),
        _locks: locks,
    })
}

pub(crate) fn identity(serial: &str) -> String {
    let digest = Sha256::digest(serial.as_bytes());
    hex_lower(digest.as_slice())
}

fn journal_path(directory: &Path) -> PathBuf {
    directory
        .parent()
        .unwrap_or(directory)
        .join("usb-input.sqlite3")
}

fn pending_at(db_path: &Path, identity: &str) -> Result<Option<(String, String)>, String> {
    match fs::metadata(db_path) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ERR_JOURNAL.to_string()),
    }
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(journal_error)?;
    conn.busy_timeout(SQLITE_TIMEOUT).map_err(journal_error)?;
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'",
            [],
            |row| row.get(0),
        )
        .map_err(journal_error)?;
    if tables == 0 {
        // A process can stop after creating the file, before recording a command.
        return Ok(None);
    }
    conn.query_row(
        "SELECT id, action FROM input_commands WHERE target = ?1 AND status = 'unknown'",
        params![identity],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )
    .optional()
    .map_err(journal_error)
}

fn ensure_dir(directory: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)
}

pub(crate) fn ensure_db_file(path: &Path) -> io::Result<()> {
    let mut options = File::options();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map(|_| ())
}

pub(crate) fn open_lock(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn valid_action(action: &str) -> bool {
    let mut chars = action.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && action.len() <= 40
}

fn uuid4_hex() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| ERR_JOURNAL.to_string())?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(hex_lower(&bytes))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as i64)
        .unwrap_or(0)
}

fn journal_error<E>(_error: E) -> String {
    ERR_JOURNAL.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn conflict_and_release() {
        let temp = tempdir().unwrap();
        let directory = temp.path().join("device-input");
        let first = claim(&directory, "SERIAL-1").unwrap();
        assert!(claim(&directory, "SERIAL-1").is_err());
        assert!(directory
            .join(format!("usb-{}.lock", identity("SERIAL-1")))
            .exists());
        drop(first);
        assert!(claim(&directory, "SERIAL-1").is_ok());
    }

    #[test]
    fn owner_limit_and_slot_release() {
        let temp = tempdir().unwrap();
        let directory = temp.path().join("device-input");
        let mut leases = Vec::new();
        for index in 0..MAX_INPUT_OWNERS {
            leases.push(claim(&directory, &format!("SERIAL-{index}")).unwrap());
        }
        assert!(claim(&directory, "SERIAL-OVER").is_err());
        leases.pop();
        assert!(claim(&directory, "SERIAL-OVER").is_ok());
    }

    #[test]
    fn pending_and_error_recovery() {
        let temp = tempdir().unwrap();
        let directory = temp.path().join("device-input");
        let lease = claim(&directory, "SERIAL-1").unwrap();
        assert_eq!(lease.begin("Bad").unwrap_err(), ERR_ACTION);
        assert_eq!(lease.begin("").unwrap_err(), ERR_ACTION);

        let id = lease.begin("tap").unwrap();
        assert_eq!(id.len(), 32);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(lease.begin("tap").unwrap_err(), ERR_JOURNAL);

        let other = claim(&directory, "SERIAL-2").unwrap();
        assert_eq!(other.finish(&id, "confirmed").unwrap_err(), ERR_CHANGED);
        drop(other);

        assert_eq!(lease.finish(&id, "invalid").unwrap_err(), ERR_OUTCOME);
        assert_eq!(
            lease.finish("missing", "confirmed").unwrap_err(),
            ERR_CHANGED
        );
        lease.finish(&id, "not_sent").unwrap();
        // Repeating finish must fail because the outcome is already final.
        assert_eq!(lease.finish(&id, "confirmed").unwrap_err(), ERR_CHANGED);

        let second = lease.begin("swipe").unwrap();
        lease.finish(&second, "reconciled").unwrap();
        let third = lease.begin("tap").unwrap();
        lease.finish(&third, "confirmed").unwrap();
        drop(lease);

        // A lease dropped with an unresolved command leaves the journal pending.
        let lease = claim(&directory, "SERIAL-1").unwrap();
        let unresolved = lease.begin("tap").unwrap();
        assert_eq!(unresolved.len(), 32);
        drop(lease);
        assert!(temp.path().join("usb-input.sqlite3").exists());
        assert_eq!(claim(&directory, "SERIAL-1").err().unwrap(), ERR_PENDING);

        // Check pending detection independently of this process's locks and fix
        // the row directly to prove a later claim recovers.
        {
            let conn = Connection::open_with_flags(
                temp.path().join("usb-input.sqlite3"),
                OpenFlags::SQLITE_OPEN_READ_WRITE,
            )
            .unwrap();
            conn.execute(
                "UPDATE input_commands SET status = 'reconciled' WHERE id = ?1",
                params![unresolved],
            )
            .unwrap();
        }
        let recovered = claim(&directory, "SERIAL-1").unwrap();
        drop(recovered);
    }
}

#[test]
fn reconcile_requires_idle_device_and_exact_pending_command() {
    let reconcile =
        |dir: &Path, s: &str, item: &(String, String)| reconcile_checked(dir, s, item, || Ok(()));
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("device-input");
    let lease = claim(&dir, "a").unwrap();
    let id = lease.begin("tap").unwrap();
    let item = pending(&dir, "a").unwrap().unwrap();
    assert_eq!(item.0, id);
    assert!(reconcile(&dir, "a", &item).is_err());
    drop(lease);
    assert!(reconcile(&dir, "b", &item).is_err());
    assert!(reconcile(&dir, "a", &("old".into(), item.1.clone())).is_err());
    assert!(claim(&dir, "a").is_err());
    assert!(reconcile_checked(&dir, "a", &item, || Err("USB_SESSION_CHANGED".into())).is_err());
    assert_eq!(pending(&dir, "a").unwrap().as_ref(), Some(&item));
    reconcile(&dir, "a", &item).unwrap();
    assert!(reconcile(&dir, "a", &item).is_err());
    assert!(claim(&dir, "a").is_ok());
}
