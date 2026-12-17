//! Single-phone Android proxy changes. A lost reply is resolved by reading the
//! device, never by replaying the write. Compatible with Desktop's v2 journal.
use crate::{
    input,
    network_profile::{self, valid_endpoint, Profile},
    usb::{Device, Session},
};
use rusqlite::{params, Connection, OptionalExtension};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, &'static str>;
const DB: &str = "Не удалось проверить журнал HTTP-прокси";
const BUSY: &str = "Телефон занят или ожидает сверки предыдущей команды";
const UNKNOWN: &str = "Исход неизвестен. Подключите тот же телефон и нажмите «Сверить состояние».";
const CONFLICT: &str = "Параметры изменились вне DroidHub. Запись заблокирована.";
const CHANGED: &str = "Изменился профиль или подключение. Подготовьте действие заново.";
const INVALID: &str = "Нужен корректный HTTP-прокси без логина и пароля";
const NONE: &str = "Для телефона нет снимка прежних настроек";
const OFF: &str = ":0";
const FILE: &str = "network-profiles.sqlite3";

// Keep the provider name on Android. Only the mode can be written.
const DNS_UNKNOWN: &str =
    "Результат не подтверждён. Подключите тот же телефон и нажмите «Сверить DNS».";
const DNS_CHANGED: &str = "Изменились параметры DNS или подключение. Повторите диагностику.";
pub struct DnsPlan {
    dir: PathBuf,
    serial: String,
    transport: String,
    session: Session,
    provider: Zeroizing<String>,
    created: Instant,
}
fn dns_state(device: &Device<'_>, session: &Session) -> Result<(&'static str, Zeroizing<String>)> {
    session.check().map_err(|_| DNS_CHANGED)?;
    let raw = Zeroizing::new(device.execute(
        "exec:settings get global private_dns_mode && settings get global private_dns_specifier",
        false, Some(session)).map_err(|_| DNS_CHANGED)?);
    session.check().map_err(|_| DNS_CHANGED)?;
    let mut lines = std::str::from_utf8(&raw).map_err(|_| DNS_CHANGED)?.lines();
    let mode = match lines.next() {
        Some("hostname") => "hostname",
        Some("off") => "off",
        Some("opportunistic" | "null") => "auto",
        _ => return Err(DNS_CHANGED),
    };
    let provider = lines.next().ok_or(DNS_CHANGED)?;
    if lines.next().is_some()
        || provider.len() > 253
        || provider
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
        || (mode == "hostname" && matches!(provider, "" | "null"))
    {
        return Err(DNS_CHANGED);
    }
    Ok((mode, Zeroizing::new(provider.to_owned())))
}
impl DnsPlan {
    pub fn prepare(s: &str, t: &str) -> Result<Self> {
        Self::prepare_in(crate::paths::storage_dir(), s, t)
    }
    pub(crate) fn prepare_in(dir: PathBuf, s: &str, t: &str) -> Result<Self> {
        if !crate::pilot_usb::local(s) || crate::pilot_usb::valid_transport(t).is_none() {
            return Err(DNS_CHANGED);
        }
        let session = Session::open().map_err(|_| DNS_CHANGED)?;
        let (mode, provider) = dns_state(&Device::new(s, t), &session)?;
        if mode != "hostname" {
            return Err("Ручной режим частного DNS не включён.");
        }
        Ok(Self {
            dir,
            serial: s.into(),
            transport: t.into(),
            session,
            provider,
            created: Instant::now(),
        })
    }
    pub fn expired(&self) -> bool {
        self.created.elapsed() >= Duration::from_secs(60)
    }
    pub fn execute(self) -> Result<&'static str> {
        let dir = self.dir.join("device-input");
        let lease = input::claim(&dir, &self.serial).map_err(|_| BUSY)?;
        let device = Device::new(&self.serial, &self.transport);
        let (mode, provider) = dns_state(&device, &self.session)?;
        if mode != "hostname" || provider != self.provider || self.expired() {
            return Err(DNS_CHANGED);
        }
        expire_exit(&self.dir, &self.serial)?;
        self.session.check().map_err(|_| DNS_CHANGED)?;
        let id = lease.begin("private_dns_off").map_err(|_| BUSY)?;
        let _reply = device.execute(
            "exec:settings put global private_dns_mode off",
            false,
            Some(&self.session),
        );
        if dns_state(&device, &self.session)
            .map_err(|_| DNS_UNKNOWN)?
            .0
            != "off"
        {
            return Err(DNS_UNKNOWN);
        }
        lease.finish(&id, "confirmed").map_err(|_| DNS_UNKNOWN)?;
        Ok("Частный DNS отключён. Проверьте сеть повторно.")
    }
    pub fn reconcile(s: &str, t: &str) -> Result<&'static str> {
        Self::reconcile_in(&crate::paths::storage_dir(), s, t)
    }
    pub(crate) fn reconcile_in(dir: &Path, s: &str, t: &str) -> Result<&'static str> {
        if !crate::pilot_usb::local(s) || crate::pilot_usb::valid_transport(t).is_none() {
            return Err(DNS_CHANGED);
        }
        let (lease, pending) = input::claim_dns(&dir.join("device-input"), s).map_err(|_| BUSY)?;
        let session = Session::open().map_err(|_| DNS_CHANGED)?;
        let (mode, _) = dns_state(&Device::new(s, t), &session)?;
        if let Some(id) = pending {
            if mode != "off" {
                return Err("DNS не отключён. Сверьте телефон вручную в разделе «Экран телефона».");
            }
            lease.finish(&id, "reconciled").map_err(|_| DNS_UNKNOWN)?;
        }
        Ok(match mode {
            "off" => "Частный DNS отключён.",
            "hostname" => "Частный DNS задан вручную.",
            _ => "Частный DNS в автоматическом режиме или используется системное значение.",
        })
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Apply,
    Clear,
    Restore,
    Read,
}

#[derive(PartialEq, Eq)]
struct State {
    original: String,
    confirmed: String,
    requested: Option<String>,
    action: String,
    operation: String,
}
fn valid(s: &str) -> bool {
    s == OFF || (s.len() <= 259 && valid_endpoint(s))
}
fn state(db: &Connection, s: &str) -> Result<Option<State>> {
    let row=db.query_row("SELECT original,confirmed,requested,action,operation_id FROM proxy_state WHERE serial=?",[s],|r|Ok(State{
        original:r.get(0)?,confirmed:r.get(1)?,requested:r.get(2)?,action:r.get(3)?,operation:r.get(4)?
    })).optional().map_err(|_|DB)?;
    if let Some(v) = &row {
        if !valid(&v.original)
            || !valid(&v.confirmed)
            || v.requested.as_deref().is_some_and(|x| !valid(x))
            || !matches!(v.action.as_str(), "apply" | "clear" | "restore")
        {
            return Err(DB);
        }
    }
    Ok(row)
}
fn open(dir: &Path) -> Result<Connection> {
    let path = dir.join(FILE);
    input::ensure_db_file(&path).map_err(|_| DB)?;
    let mut db = Connection::open(path).map_err(|_| DB)?;
    db.busy_timeout(Duration::from_millis(300))
        .map_err(|_| DB)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| DB)?;
    let version: i64 = tx
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|_| DB)?;
    if version == 0 {
        tx.execute_batch("CREATE TABLE IF NOT EXISTS proxy_state(serial TEXT PRIMARY KEY,original TEXT NOT NULL,confirmed TEXT NOT NULL,requested TEXT,action TEXT NOT NULL,operation_id TEXT NOT NULL,transport_id TEXT NOT NULL,updated_at TEXT NOT NULL)").map_err(|_|DB)?;
    }
    if matches!(version, 0 | 1) {
        tx.execute_batch("CREATE TABLE IF NOT EXISTS http_proxy_profiles(name TEXT PRIMARY KEY,endpoint TEXT NOT NULL); PRAGMA user_version=2").map_err(|_|DB)?;
    } else if version != 2 {
        return Err(DB);
    }
    tx.prepare("SELECT serial,original,confirmed,requested,action,operation_id,transport_id,updated_at FROM proxy_state LIMIT 0").map_err(|_|DB)?;
    tx.commit().map_err(|_| DB)?;
    Ok(db)
}
fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.chars().count()<=60 && name.chars().all(|c| !c.is_control() && (!c.is_whitespace()||c==' ') && !matches!(c,'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'))
}
pub fn saved(dir: &Path) -> Result<Vec<(String, Zeroizing<String>)>> {
    let path = dir.join(FILE);
    if !path.try_exists().map_err(|_| DB)? {
        return Ok(Vec::new());
    }
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| DB)?;
    db.busy_timeout(Duration::from_millis(250))
        .map_err(|_| DB)?;
    let v: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|_| DB)?;
    if v < 2
        && !db
            .table_exists(None, "http_proxy_profiles")
            .map_err(|_| DB)?
    {
        return Ok(Vec::new());
    }
    if !matches!(v, 0..=2) {
        return Err(DB);
    }
    let mut stmt = db
        .prepare("SELECT name,endpoint FROM http_proxy_profiles ORDER BY name")
        .map_err(|_| DB)?;
    let mut rows = stmt.query([]).map_err(|_| DB)?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next().map_err(|_| DB)? {
        let name: String = row.get(0).map_err(|_| DB)?;
        let value = Zeroizing::new(row.get::<_, String>(1).map_err(|_| DB)?);
        if !valid_name(&name) || !valid_endpoint(&value) || !valid(&value) {
            return Err(DB);
        }
        entries.push((name, value));
    }
    Ok(entries)
}
pub fn save(dir: &Path, name: &str, endpoint: &str) -> Result<()> {
    let name = name.trim();
    if !valid_name(name) {
        return Err("Укажите имя от 1 до 60 печатных символов");
    }
    if !valid_endpoint(endpoint) || !valid(endpoint) {
        return Err(INVALID);
    }
    std::fs::create_dir_all(dir).map_err(|_| DB)?;
    let count=open(dir)?.execute("INSERT INTO http_proxy_profiles(name,endpoint) VALUES(?,?) ON CONFLICT(name) DO NOTHING",params![name,endpoint]).map_err(|_|DB)?;
    if count == 0 {
        return Err("Это имя уже занято");
    }
    Ok(())
}

fn finish(db: &Connection, s: &str, op: &str, observed: &str, restore: bool) -> Result<()> {
    let count=if restore{
        db.execute("DELETE FROM proxy_state WHERE serial=? AND operation_id=? AND requested IS NOT NULL",params![s,op])
    }else{
        db.execute("UPDATE proxy_state SET confirmed=?,requested=NULL,updated_at=strftime('%Y-%m-%dT%H:%M:%S+00:00','now') WHERE serial=? AND operation_id=? AND requested IS NOT NULL",params![observed,s,op])
    }.map_err(|_|UNKNOWN)?;
    if count != 1 {
        return Err(UNKNOWN);
    }
    Ok(())
}
fn operate(
    dir: &Path,
    s: &str,
    tid: &str,
    action: Action,
    endpoint: Option<&str>,
    mut io: impl FnMut(Option<&str>) -> Result<String>,
) -> Result<&'static str> {
    let (lease, pending) = input::claim_proxy(&dir.join("device-input"), s).map_err(|_| BUSY)?;
    let lock = input::open_lock(&dir.join(format!("{FILE}.{}.lock", input::identity(s))))
        .map_err(|_| DB)?;
    lock.try_lock().map_err(|_| BUSY)?;
    let db = open(dir)?;
    let saved = state(&db, s)?;
    let old = saved.as_ref();
    let requested = old.and_then(|v| v.requested.as_deref());
    if pending.is_some() && requested.is_none() {
        return Err(BUSY);
    }
    if action != Action::Read && requested.is_some() {
        return Err(UNKNOWN);
    }
    let current = io(None)?;
    if !valid(&current) {
        return Err(INVALID);
    }
    if let (Some(row), Some(wanted)) = (old, requested) {
        if current != wanted && current != row.confirmed {
            return Err(CONFLICT);
        }
        if let Some(id) = pending {
            lease.finish(&id, "reconciled").map_err(|_| UNKNOWN)?;
        }
        finish(
            &db,
            s,
            &row.operation,
            &current,
            current == wanted && row.action == "restore",
        )?;
        return Ok(if current == wanted {
            "Запрошенное значение подтверждено чтением"
        } else {
            "Подтверждено прежнее значение. Команда не повторялась."
        });
    }
    if old.is_some_and(|row| row.confirmed != current) {
        return Err(CONFLICT);
    }
    let (verb, wanted) = match action {
        Action::Read => {
            return Ok(if current == OFF {
                "Системный HTTP-прокси отключён"
            } else {
                "Системный HTTP-прокси задан"
            })
        }
        Action::Restore => ("restore", old.ok_or(NONE)?.original.as_str()),
        Action::Clear => ("clear", OFF),
        Action::Apply => (
            "apply",
            endpoint
                .filter(|e| valid_endpoint(e) && valid(e))
                .ok_or(INVALID)?,
        ),
    };
    if current == wanted {
        if action == Action::Restore {
            db.execute(
                "DELETE FROM proxy_state WHERE serial=? AND requested IS NULL",
                [s],
            )
            .map_err(|_| DB)?;
        }
        return Ok("Настройки уже совпадают. Запись не требовалась.");
    }
    let op:String=db.query_row("INSERT INTO proxy_state(serial,original,confirmed,requested,action,operation_id,transport_id,updated_at)
        VALUES(?1,?2,?2,?3,?4,lower(hex(randomblob(16))),?5,strftime('%Y-%m-%dT%H:%M:%S+00:00','now'))
        ON CONFLICT(serial) DO UPDATE SET requested=excluded.requested,action=excluded.action,operation_id=excluded.operation_id,
        transport_id=excluded.transport_id,updated_at=excluded.updated_at WHERE proxy_state.requested IS NULL AND proxy_state.confirmed=excluded.confirmed
        RETURNING operation_id",params![s,current,wanted,verb,tid],|r|r.get(0)).map_err(|_|DB)?;
    let intent = lease.begin("http_proxy").map_err(|_| UNKNOWN)?;
    if io(Some(wanted)).is_err() || io(None).as_deref() != Ok(wanted) {
        return Err(UNKNOWN);
    }
    lease.finish(&intent, "confirmed").map_err(|_| UNKNOWN)?;
    finish(&db, s, &op, wanted, action == Action::Restore)?;
    Ok(if action == Action::Restore {
        "Прежняя настройка восстановлена и проверена"
    } else {
        "Системный HTTP-прокси проверен после записи"
    })
}

// Invalidate only the freshness marker. A lost ADB reply may still mean that
// Android changed the route. Keep the old IP available as historical data.
fn expire_exit(dir: &Path, serial: &str) -> Result<()> {
    let path = dir.join("network-module.sqlite3");
    if !path.try_exists().map_err(|_| DB)? {
        return Ok(());
    }
    let mut db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|_| DB)?;
    db.busy_timeout(Duration::from_millis(300))
        .map_err(|_| DB)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| DB)?;
    let version: i64 = tx
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|_| DB)?;
    if !matches!(version, 0 | 1) {
        return Err(DB);
    }
    if tx.table_exists(None, "phone_exit_states").map_err(|_| DB)? {
        tx.execute(
            "UPDATE phone_exit_states SET checked_at='' WHERE serial=?",
            [serial],
        )
        .map_err(|_| DB)?;
    }
    tx.commit().map_err(|_| DB)
}

fn observe(device: &Device<'_>, session: &Session) -> Result<String> {
    session.check().map_err(|_| CHANGED)?;
    let raw = Zeroizing::new(
        device
            .read_in_session("proxy_settings", &serde_json::Value::Null, Some(session))
            .map_err(|_| CHANGED)?,
    );
    session.check().map_err(|_| CHANGED)?;
    Ok(network_profile::proxy(&raw)?.0.unwrap_or(OFF).to_owned())
}

pub struct Plan {
    dir: PathBuf,
    serial: String,
    transport: String,
    session: Session,
    created: Instant,
    action: Action,
    profile: Option<Profile>,
    before: String,
    description: String,
    saved: Option<State>,
}
pub fn prepare(serial: &str, transport: &str, action: Action) -> Result<Plan> {
    prepare_in(crate::paths::storage_dir(), serial, transport, action)
}
pub(crate) fn prepare_in(dir: PathBuf, s: &str, t: &str, mut action: Action) -> Result<Plan> {
    if !crate::pilot_usb::local(s) || crate::pilot_usb::valid_transport(t).is_none() {
        return Err(CHANGED);
    }
    let profile = if action == Action::Apply {
        let p = network_profile::load(&dir.join("network-module.sqlite3"), s)?;
        match p.mode.as_str() {
            "direct" => action = Action::Clear,
            "http_proxy" if valid(&p.endpoint) && valid_endpoint(&p.endpoint) => {}
            "http_proxy" => return Err(INVALID),
            _ => return Err("Выберите привязку HTTP-прокси или прямое подключение"),
        }
        Some(p)
    } else {
        None
    };
    let session = Session::open().map_err(|_| CHANGED)?;
    let before = observe(&Device::new(s, t), &session)?;
    let saved = if dir.join(FILE).try_exists().map_err(|_| DB)? {
        let db =
            Connection::open_with_flags(dir.join(FILE), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|_| DB)?;
        state(&db, s)?
    } else {
        None
    };
    if action != Action::Read {
        if saved.as_ref().is_some_and(|v| v.requested.is_some()) {
            return Err(UNKNOWN);
        }
        if saved.as_ref().is_some_and(|v| v.confirmed != before) {
            return Err(CONFLICT);
        }
    }
    let display = |v: &str| {
        if v == OFF {
            "отключён".to_owned()
        } else {
            v.to_owned()
        }
    };
    let description = match action {
        Action::Read => String::new(),
        Action::Clear => format!("Отключить HTTP-прокси. Сейчас {}", display(&before)),
        Action::Restore => format!(
            "Восстановить HTTP-прокси · {} → {}",
            display(&before),
            display(&saved.as_ref().ok_or(NONE)?.original)
        ),
        Action::Apply => format!(
            "HTTP-прокси · {} → {}",
            display(&before),
            display(&profile.as_ref().ok_or(INVALID)?.endpoint)
        ),
    };
    Ok(Plan {
        dir,
        serial: s.to_owned(),
        transport: t.to_owned(),
        session,
        created: Instant::now(),
        action,
        profile,
        before,
        description,
        saved,
    })
}
impl Plan {
    pub fn expired(&self) -> bool {
        self.created.elapsed() > Duration::from_secs(60)
    }
    pub fn description(&self) -> &str {
        &self.description
    }
    fn check(&self) -> Result<()> {
        if self.expired() {
            return Err(CHANGED);
        }
        self.session.check().map_err(|_| CHANGED)?;
        if let Some(expected) = &self.profile {
            if network_profile::load(&self.dir.join("network-module.sqlite3"), &self.serial)?
                != *expected
            {
                return Err(CHANGED);
            }
        }
        Ok(())
    }
    pub fn execute(self) -> Result<&'static str> {
        self.check()?;
        let device = Device::new(&self.serial, &self.transport);
        let mut first = true;
        operate(
            &self.dir,
            &self.serial,
            &self.transport,
            self.action,
            self.profile.as_ref().map(|p| p.endpoint.as_str()),
            |write| {
                if let Some(wanted) = write {
                    self.check()?;
                    if !valid(wanted) || observe(&device, &self.session)? != self.before {
                        return Err(CHANGED);
                    }
                    expire_exit(&self.dir, &self.serial)?;
                    self.check()?;
                    let command =
                        Zeroizing::new(format!("exec:settings put global http_proxy {wanted}"));
                    let output = device
                        .execute(&command, false, Some(&self.session))
                        .map_err(|_| UNKNOWN)?;
                    if !output.trim_ascii().is_empty() {
                        return Err(UNKNOWN);
                    }
                    return Ok(String::new());
                }
                let current = observe(&device, &self.session)?;
                if first {
                    first = false;
                    if self.action != Action::Read {
                        let db = Connection::open_with_flags(
                            self.dir.join(FILE),
                            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                        )
                        .map_err(|_| DB)?;
                        if current != self.before || state(&db, &self.serial)? != self.saved {
                            return Err(CHANGED);
                        }
                    }
                }
                Ok(current)
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    const FIRST: &str = "original.example:8000";
    const SECOND: &str = "second.example:3128";
    fn change(
        dir: &Path,
        current: &mut String,
        action: Action,
        target: Option<&str>,
    ) -> Result<&'static str> {
        operate(dir, "A", "7", action, target, |value| {
            if let Some(value) = value {
                *current = value.into();
                Ok(String::new())
            } else {
                Ok(current.clone())
            }
        })
    }
    #[test]
    fn original_survives_multiple_changes_and_clear() {
        let d = tempdir().unwrap();
        let dir = d.path();
        let mut current = FIRST.to_string();
        assert_eq!(change(dir, &mut current, Action::Restore, None), Err(NONE));
        for next in [SECOND, "next.example:8000"] {
            change(dir, &mut current, Action::Apply, Some(next)).unwrap();
            assert_eq!(current, next);
        }
        change(dir, &mut current, Action::Clear, None).unwrap();
        assert_eq!(current, OFF);
        let db = open(dir).unwrap();
        let row = state(&db, "A").unwrap().unwrap();
        assert_eq!(row.original, FIRST);
        assert_eq!(row.confirmed, OFF);
        assert!(row.requested.is_none());
        change(dir, &mut current, Action::Restore, None).unwrap();
        assert_eq!(current, FIRST);
        assert!(state(&db, "A").unwrap().is_none());
        assert!(input::pending(&dir.join("device-input"), "A")
            .unwrap()
            .is_none());
    }
    #[test]
    fn interruption_requires_observation_never_replay() {
        for seen in [FIRST, SECOND, OFF] {
            let d = tempdir().unwrap();
            let dir = d.path();
            let mut writes = 0;
            let lost = operate(dir, "A", "7", Action::Apply, Some(SECOND), |write| {
                if let Some(value) = write {
                    writes += 1;
                    assert_eq!(value, SECOND);
                    let row = state(&open(dir).unwrap(), "A").unwrap().unwrap();
                    assert_eq!(row.requested.as_deref(), Some(SECOND));
                    assert_eq!(
                        input::pending(&dir.join("device-input"), "A")
                            .unwrap()
                            .unwrap()
                            .1,
                        "http_proxy"
                    );
                    Err("USB_SESSION_CHANGED")
                } else {
                    Ok(FIRST.to_owned())
                }
            });
            assert_eq!(lost, Err(UNKNOWN));
            assert_eq!(writes, 1);
            assert_eq!(
                operate(dir, "A", "9", Action::Clear, None, |_| panic!()),
                Err(UNKNOWN)
            );
            let read = operate(dir, "A", "9", Action::Read, None, |write| {
                assert!(write.is_none());
                Ok(seen.into())
            });
            let pending = input::pending(&dir.join("device-input"), "A").unwrap();
            if seen == OFF {
                assert_eq!(read, Err(CONFLICT));
                assert!(pending.is_some());
            } else {
                read.unwrap();
                assert!(pending.is_none());
                let row = state(&open(dir).unwrap(), "A").unwrap().unwrap();
                assert!(row.requested.is_none());
                assert_eq!(row.confirmed, seen);
            }
        }
    }
    #[test]
    fn interrupted_restore_reconciles_and_releases_snapshot() {
        let d = tempdir().unwrap();
        let dir = d.path();
        let mut current = FIRST.into();
        change(dir, &mut current, Action::Clear, None).unwrap();
        assert_eq!(
            operate(dir, "A", "7", Action::Restore, None, |write| {
                if write.is_some() {
                    Err("TIMEOUT")
                } else {
                    Ok(OFF.into())
                }
            }),
            Err(UNKNOWN)
        );
        operate(dir, "A", "8", Action::Read, None, |write| {
            assert!(write.is_none());
            Ok(FIRST.into())
        })
        .unwrap();
        assert!(state(&open(dir).unwrap(), "A").unwrap().is_none());
    }
    #[test]
    fn conflicts_and_other_intents_block_changes() {
        let d = tempdir().unwrap();
        let dir = d.path();
        let mut current = FIRST.into();
        for bad in ["host:0", "host:8080;id", "user@host:80", ":0"] {
            assert_eq!(
                change(dir, &mut current, Action::Apply, Some(bad)),
                Err(INVALID)
            );
        }
        change(dir, &mut current, Action::Clear, None).unwrap();
        current = SECOND.into();
        assert_eq!(
            change(dir, &mut current, Action::Restore, None),
            Err(CONFLICT)
        );
        assert_eq!(current, SECOND);
        let input_dir = dir.join("device-input");
        let id = input::claim(&input_dir, "A").unwrap().begin("tap").unwrap();
        assert_eq!(
            operate(dir, "A", "7", Action::Read, None, |_| panic!()),
            Err(BUSY)
        );
        assert_eq!(
            input::pending(&input_dir, "A").unwrap(),
            Some((id, "tap".into()))
        );
    }
    #[test]
    fn upgrades_legacy_journal_refuses_future_versions() {
        let d = tempdir().unwrap();
        let dir = d.path();
        let db = Connection::open(dir.join(FILE)).unwrap();
        db.execute_batch("CREATE TABLE proxy_state(serial TEXT PRIMARY KEY,original,confirmed,requested,action,operation_id,transport_id,updated_at);
            INSERT INTO proxy_state VALUES('A','original.example:8000',':0',null,'clear','old','5','2025'); PRAGMA user_version=1;").unwrap();
        let mut current = OFF.into();
        change(dir, &mut current, Action::Restore, None).unwrap();
        assert_eq!(current, FIRST);
        drop(db);
        let db = Connection::open(dir.join(FILE)).unwrap();
        assert_eq!(
            db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert!(db.table_exists(None, "http_proxy_profiles").unwrap());
        db.execute_batch("PRAGMA user_version=3").unwrap();
        assert_eq!(
            operate(dir, "A", "7", Action::Clear, None, |_| panic!()),
            Err(DB)
        );
    }
}

#[test]
fn saved_profiles_keep_original_and_only_accept_plain_endpoints() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("Desktop");
    assert!(saved(&dir).unwrap().is_empty() && !dir.exists());
    for name in ["", "a\nb", "a\u{202e}b", &"x".repeat(61)] {
        assert!(save(&dir, name, "office.example:80").is_err());
    }
    assert!(save(&dir, "name", "user:password@office.example:80").is_err());
    assert!(!dir.exists());
    save(&dir, " Работа ", "office.example:80").unwrap();
    save(&dir, "Дом", "home.example:8000").unwrap();
    assert!(save(&dir, "Работа", "other.example:80").is_err());
    let profiles = saved(&dir).unwrap();
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0].0, "Дом");
    assert_eq!(profiles[1].1.as_str(), "office.example:80");
    assert!(!dir.join("usb-input.sqlite3").exists());
    open(&dir)
        .unwrap()
        .execute(
            "INSERT INTO http_proxy_profiles VALUES('bad','private@host:80')",
            [],
        )
        .unwrap();
    assert_eq!(saved(&dir).err(), Some(DB));
}
