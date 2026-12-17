//! One-time import into the separate Rust Lab directory. Never merge live state.
use crate::{backup, paths, vault};
use rusqlite::Connection;
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyFile {
    Network,
    Vault,
}
impl LegacyFile {
    pub fn name(self) -> &'static str {
        match self {
            Self::Network => "network-module.sqlite3",
            Self::Vault => "vault.dhv",
        }
    }
    pub fn import(self) -> Result<(), String> {
        let source = paths::desktop_import_dir();
        let target = paths::storage_dir();
        copy(self, &source, &target, |path| vault::list(path).map(|_| ()))
    }
}

fn network_schema(db: &Connection) -> rusqlite::Result<()> {
    if db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? != 1
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type IN ('trigger','view'))",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    for sql in [
        "SELECT id,name,protocol,entry_host,entry_port,exit_host,exit_port,expected_country,vless_template,notes,is_active,updated_at FROM cascade_profiles LIMIT 0",
        "SELECT serial,slot_name,mode,cascade_id,endpoint,vless_uri,expected_country,rotation_url,updated_at FROM phone_bindings LIMIT 0",
        "SELECT serial,exit_ip,country_code,country_name,city,isp,vpn_active,http_proxy,private_dns_mode,wifi_ssid,probe_method,checked_at,last_error FROM phone_exit_states LIMIT 0",
    ] { db.prepare(sql)?; }
    Ok(())
}

fn copy(
    kind: LegacyFile,
    source: &Path,
    target: &Path,
    verify: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let src = source.join(kind.name());
    let dst = target.join(kind.name());
    let error = "Не удалось скопировать данные. Проверьте свободное место и права доступа.";
    let collision = "В Rust Lab уже есть данные этого раздела. Они сохранены без изменений.";
    if source == target || dst.symlink_metadata().is_ok() {
        return Err(collision.into());
    }
    let meta = src
        .symlink_metadata()
        .map_err(|_| "Файл Python-версии не найден или недоступен.")?;
    if !meta.is_file() || !source.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err("Проверьте исходную папку Desktop.".into());
    }
    fs::create_dir_all(target).map_err(|_| error)?;
    if !target.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(error.into());
    }
    match kind {
        LegacyFile::Network => {
            for ext in ["-wal", "-shm", "-journal"] {
                match source
                    .join(format!("{}{ext}", kind.name()))
                    .symlink_metadata()
                {
                    Ok(m) if m.is_file() => (),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    _ => return Err("Некорректный служебный файл базы сети.".into()),
                }
            }
            backup::online(&src, &dst, network_schema, network_schema).map_err(|e| {
                if e.kind() == io::ErrorKind::AlreadyExists {
                    collision
                } else {
                    "Не удалось проверить и перенести базу сети Desktop."
                }
            })?;
        }
        LegacyFile::Vault => {
            const MAX: u64 = 4 * 1024 * 1024;
            if meta.len() > MAX {
                return Err("Превышен размер файла Хранилища.".into());
            }
            let mut stage = tempfile::NamedTempFile::new_in(target).map_err(|_| error)?;
            let mut input = fs::File::open(src).map_err(|_| error)?.take(MAX + 1);
            let n = io::copy(&mut input, &mut stage).map_err(|_| error)?;
            if n == 0 || n != meta.len() {
                return Err("Файл Хранилища изменился. Повторите импорт.".into());
            }
            stage
                .flush()
                .and_then(|_| stage.as_file().sync_all())
                .map_err(|_| error)?;
            verify(stage.path())?;
            stage.persist_noclobber(dst).map_err(|e| {
                if e.error.kind() == io::ErrorKind::AlreadyExists {
                    collision
                } else {
                    error
                }
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encrypted_copy_publishes_only_after_verification_and_never_replaces() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let kind = LegacyFile::Vault;
        let old = a.path().join(kind.name());
        let new = b.path().join(kind.name());
        fs::write(&old, b"encrypted fixture").unwrap();
        assert!(copy(kind, a.path(), b.path(), |_| Err("wrong key".into())).is_err());
        assert_eq!(b.path().read_dir().unwrap().count(), 0);
        copy(kind, a.path(), b.path(), |p| {
            assert_eq!(fs::read(p).unwrap(), b"encrypted fixture");
            Ok(())
        })
        .unwrap();
        fs::write(&old, b"changed").unwrap();
        assert!(copy(kind, a.path(), b.path(), |_| panic!()).is_err());
        assert_eq!(fs::read(new).unwrap(), b"encrypted fixture");
        assert_eq!(fs::read(old).unwrap(), b"changed");
    }
    #[test]
    fn network_import_checks_schema_and_wal_without_overwriting() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let kind = LegacyFile::Network;
        let dst = b.path().join(kind.name());
        let db = Connection::open(a.path().join(kind.name())).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA user_version=1;
            CREATE TABLE cascade_profiles(id,name,protocol,entry_host,entry_port,exit_host,exit_port,expected_country,vless_template,notes,is_active,updated_at);
            CREATE TABLE phone_bindings(serial,slot_name,mode,cascade_id,endpoint,vless_uri,expected_country,rotation_url,updated_at);").unwrap();
        let import = || copy(kind, a.path(), b.path(), |_| panic!());
        assert!(import().is_err() && !dst.exists());
        db.execute_batch("CREATE TABLE phone_exit_states(serial,exit_ip,country_code,country_name,city,isp,vpn_active,http_proxy,private_dns_mode,wifi_ssid,probe_method,checked_at,last_error);
            INSERT INTO phone_bindings(serial) VALUES('A');").unwrap();
        import().unwrap();
        db.execute("DELETE FROM phone_bindings", []).unwrap();
        assert!(import().is_err());
        let saved = Connection::open(dst).unwrap();
        assert_eq!(
            saved
                .query_row("SELECT serial FROM phone_bindings", [], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            "A"
        );
    }
}
