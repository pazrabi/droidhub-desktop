//! Offline Desktop data snapshots. v1 matches the legacy manifest, v2 adds native files.
use crate::backup;
use rusqlite::{Connection, OpenFlags};
use serde::de::{self, Deserialize, Deserializer, Visitor};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

const MANIFEST: &str = "manifest.json";
const FORMAT: &str = "droidhub-desktop-storage-snapshot";
const ORGANIZER: &str = ".droidhub-native.json";
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn require(ok: bool) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(invalid())
    }
}
fn kind(name: &str, version: u64) -> Option<&'static str> {
    match name {
        "script-runs.sqlite3" | "network-profiles.sqlite3" | "usb-input.sqlite3" => Some("sqlite"),
        "native-runs.sqlite3" | "network-module.sqlite3" if version == 2 => Some("sqlite"),
        ORGANIZER if version == 2 => Some("json"),
        "vault.dhv" => Some("vault"),
        "device-groups.json" | "device-aliases.json" | "hub_connection.json" => Some("json"),
        _ if name
            .strip_prefix("links_")
            .and_then(|s| s.strip_suffix(".json"))
            .is_some_and(|s| {
                s.len() == 64
                    && s.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            }) =>
        {
            Some("json")
        }
        _ => None,
    }
}

// serde_json::Value alone silently accepts duplicate object keys.
struct Unique;
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Unique)
    }
}
impl<'de> Visitor<'de> for Unique {
    type Value = Self;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_map<A: de::MapAccess<'de>>(self, mut a: A) -> Result<Self, A::Error> {
        let mut keys = BTreeSet::new();
        while let Some(k) = a.next_key::<String>()? {
            if !keys.insert(k) {
                return Err(de::Error::custom("duplicate"));
            }
            a.next_value::<Self>()?;
        }
        Ok(self)
    }
    fn visit_seq<A: de::SeqAccess<'de>>(self, mut a: A) -> Result<Self, A::Error> {
        while a.next_element::<Self>()?.is_some() {}
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }
}
fn document(p: &Path) -> io::Result<Value> {
    require(p.symlink_metadata()?.is_file() && p.metadata()?.len() <= 16 * 1024 * 1024)?;
    let bytes = fs::read(p)?;
    serde_json::from_slice::<Unique>(&bytes).map_err(|_| invalid())?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    require(v.is_object())?;
    Ok(v)
}
fn validate_json(name: &str, v: Value) -> io::Result<()> {
    if name == "hub_connection.json" {
        require(v.as_object().unwrap().len() == 2 && v["connect_on_startup"].is_boolean())?;
        let raw = v["url"].as_str().ok_or_else(invalid)?;
        if !raw.is_empty() {
            let u = url::Url::parse(raw).map_err(|_| invalid())?;
            require(
                !raw.contains(['?', '#', '@', '\\'])
                    && !raw.chars().any(|c| c.is_control() || c.is_whitespace())
                    && u.port() != Some(0)
                    && u.has_host()
                    && (u.scheme() == "https"
                        || u.scheme() == "http"
                            && matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
            )?;
        }
    } else if name == ORGANIZER {
        require(v["version"] == 1 && v["aliases"].is_object() && v["groups"].is_object())?;
    }
    Ok(())
}
fn schema(db: &Connection, name: &str) -> rusqlite::Result<Option<u32>> {
    let fields = |table: &str, columns: &str| -> rusqlite::Result<()> {
        if !db.table_exists(None, table)? {
            return Err(rusqlite::Error::InvalidQuery);
        }
        db.prepare(&format!("SELECT {columns} FROM {table} LIMIT 0"))?;
        Ok(())
    };
    match name {
        "network-profiles.sqlite3" => {
            let v: u32 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if !matches!(v, 1 | 2) {
                return Err(rusqlite::Error::InvalidQuery);
            }
            fields(
                "proxy_state",
                "serial,original,confirmed,requested,action,operation_id,transport_id,updated_at",
            )?;
            if v == 2 {
                fields("http_proxy_profiles", "name,endpoint")?;
            }
            return Ok(Some(v));
        }
        "network-module.sqlite3" => fields("cascade_profiles", "id,name,protocol,updated_at")?,
        "usb-input.sqlite3" => fields("input_commands", "id,target,action,status,created")?,
        _ => backup::schema(db)?,
    }
    Ok(None)
}
fn seed(path: &Path) -> io::Result<File> {
    let mut opt = File::options();
    opt.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opt.mode(0o600);
    }
    opt.open(path)
}
fn transfer(
    src: &Path,
    out: &Path,
    name: &str,
    k: &str,
    expected: Option<&Value>,
) -> io::Result<Value> {
    let from = src.join(name);
    let to = out.join(name);
    require(from.symlink_metadata()?.is_file())?;
    if k == "sqlite" && expected.is_none() {
        for ext in ["-wal", "-shm", "-journal"] {
            match src.join(format!("{name}{ext}")).symlink_metadata() {
                Ok(m) => require(m.is_file())?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        backup::online(
            &from,
            &to,
            |db| schema(db, name).map(|_| ()),
            |db| schema(db, name),
        )?;
    } else {
        let mut dest = seed(&to)?;
        io::copy(&mut File::open(&from)?, &mut dest)?;
        dest.sync_all()?;
    }
    let mut hash = Sha256::new();
    let size = io::copy(&mut File::open(&to)?, &mut hash)?;
    let mut row =
        json!({"name":name,"kind":k,"size_bytes":size,"sha256":format!("{:x}",hash.finalize())});
    if let Some(record) = expected {
        require(record["sha256"] == row["sha256"] && record["size_bytes"] == row["size_bytes"])?;
    }
    match k {
        "json" => validate_json(name, document(&to)?)?,
        "vault" => {
            let mut head = [0; 5];
            File::open(&to)?.read_exact(&mut head)?;
            require(
                size <= 4 * 1024 * 1024
                    && ((&head == b"DHV1M" && size >= 33) || (&head == b"DHV1W" && size > 5)),
            )?;
        }
        _ => {
            let db = Connection::open_with_flags(&to, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|_| invalid())?;
            for (sql, expected) in [
                ("PRAGMA quick_check", "ok"),
                ("PRAGMA journal_mode", "delete"),
            ] {
                require(
                    db.query_row(sql, [], |r| r.get::<_, String>(0))
                        .map_err(|_| invalid())?
                        == expected,
                )?;
            }
            if let Some(v) = schema(&db, name).map_err(|_| invalid())? {
                row["schema_version"] = v.into();
            }
        }
    }
    Ok(row)
}
fn digest(doc: &Value) -> String {
    format!("{:x}", Sha256::digest(doc.to_string().as_bytes()))
}
pub(crate) fn new_dir(dst: &Path, f: impl FnOnce() -> io::Result<Value>) -> io::Result<Value> {
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    #[cfg(windows)]
    let _ = &mut b;
    b.create(dst)?;
    let result = f();
    if result.is_err() {
        let _ = fs::remove_dir_all(dst);
    }
    result
}
fn summary(action: &str, doc: &Value) -> Value {
    let files: Vec<_> = doc["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["name"])
        .collect();
    json!({"ok":true,"action":action,"file_count":files.len(),"files":files,"manifest_version":doc["version"]})
}
pub fn snapshot(src: &Path, dst: &Path, organizer: Option<&Path>) -> io::Result<Value> {
    require(src.symlink_metadata()?.is_dir())?;
    let mut files = BTreeMap::new();
    for entry in src.read_dir()? {
        let name = entry?.file_name();
        if let Some(n) = name.to_str().filter(|n| kind(n, 2).is_some()) {
            files.insert(n.to_owned(), src);
        }
    }
    if let Some(p) = organizer {
        require(
            p.file_name() == Some(ORGANIZER.as_ref())
                && files
                    .insert(ORGANIZER.to_owned(), p.parent().ok_or_else(invalid)?)
                    .is_none(),
        )?;
    }
    let version = if files.keys().any(|s| kind(s, 1).is_none()) {
        2
    } else {
        1
    };
    new_dir(dst, || {
        let mut rows = vec![];
        for (n, dir) in files {
            rows.push(transfer(dir, dst, &n, kind(&n, version).unwrap(), None)?);
        }
        let mut doc = json!({"format":FORMAT,"version":version,"files":rows});
        doc["manifest_sha256"] = digest(&doc).into();
        let mut file = seed(&dst.join(MANIFEST))?;
        writeln!(file, "{doc:#}")?;
        file.sync_all()?;
        Ok(summary("snapshot", &doc))
    })
}
pub fn restore(src: &Path, dst: &Path) -> io::Result<Value> {
    require(src.symlink_metadata()?.is_dir())?;
    let mut doc = document(&src.join(MANIFEST))?;
    let checksum = doc
        .as_object_mut()
        .unwrap()
        .remove("manifest_sha256")
        .ok_or_else(invalid)?;
    let version = doc["version"].as_u64().ok_or_else(invalid)?;
    require(
        doc.as_object().unwrap().len() == 3
            && doc["format"] == FORMAT
            && matches!(version, 1 | 2)
            && checksum == digest(&doc),
    )?;
    let rows = doc["files"].as_array().ok_or_else(invalid)?;
    let mut files = BTreeMap::new();
    for r in rows {
        let n = r["name"].as_str().ok_or_else(invalid)?;
        let k = kind(n, version).ok_or_else(invalid)?;
        require(r["kind"] == k && files.insert(n, (k, r)).is_none())?;
    }
    let mut count = 0;
    for entry in src.read_dir()? {
        let n = entry?.file_name();
        let n = n.to_str().ok_or_else(invalid)?;
        require(n == MANIFEST || files.contains_key(n))?;
        count += 1;
    }
    require(count == files.len() + 1)?;
    new_dir(dst, || {
        for (n, (k, r)) in files {
            require(transfer(src, dst, n, k, Some(r))? == *r)?;
        }
        Ok(summary("restore", &doc))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[test]
    fn legacy_snapshot_standalone_wal_and_metadata() {
        let root = tempdir().unwrap();
        let p = root.path();
        let db = Connection::open(p.join("network-profiles.sqlite3")).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL;PRAGMA user_version=2; CREATE TABLE proxy_state(serial,original,confirmed,requested,action,operation_id,transport_id,updated_at); CREATE TABLE http_proxy_profiles(name,endpoint);INSERT INTO http_proxy_profiles VALUES('test','private');").unwrap();
        fs::write(
            p.join("device-groups.json"),
            r#"{"version":1,"groups":{"A":["device"]}}"#,
        )
        .unwrap();
        fs::write(p.join("unrelated"), "ignore").unwrap();
        let out = p.join("out");
        let info = snapshot(p, &out, None).unwrap();
        assert_eq!(info["manifest_version"], 1);
        assert_eq!(info["file_count"], 2);
        assert!(!info.to_string().contains("private"));
        let dst = p.join("restored");
        restore(&out, &dst).unwrap();
        assert_eq!(dst.read_dir().unwrap().count(), 2);
        let copy = Connection::open(dst.join("network-profiles.sqlite3")).unwrap();
        assert_eq!(
            copy.query_row("SELECT endpoint FROM http_proxy_profiles", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "private"
        );
        assert!(restore(&out, &dst).is_err());
        assert!(snapshot(p, &out, None).is_err());
    }
    #[test]
    fn native_snapshot_includes_external_organizer() {
        let root = tempdir().unwrap();
        let p = root.path();
        let src = p.join("src");
        fs::create_dir(&src).unwrap();
        let _db = crate::journal::Journal::open(&src.join("native-runs.sqlite3")).unwrap();
        let org = p.join(ORGANIZER);
        fs::write(&org, r#"{"version":1,"groups":{},"aliases":{"x":"Тест"}}"#).unwrap();
        let dst = p.join("out");
        let info = snapshot(&src, &dst, Some(&org)).unwrap();
        assert_eq!(info["manifest_version"], 2);
        assert_eq!(info["file_count"], 2);
        let copy = p.join("copy");
        restore(&dst, &copy).unwrap();
        assert_eq!(
            fs::read(org).unwrap(),
            fs::read(copy.join(ORGANIZER)).unwrap()
        );
    }
    #[test]
    fn refuse_tampering_and_unlisted_files() {
        let root = tempdir().unwrap();
        let p = root.path();
        let out = p.join("out");
        let copy = p.join("copy");
        fs::write(p.join("vault.dhv"), b"DHV1Wopaque").unwrap();
        snapshot(p, &out, None).unwrap();
        fs::write(out.join("extra"), b"x").unwrap();
        assert!(restore(&out, &copy).is_err());
        fs::remove_file(out.join("extra")).unwrap();
        fs::write(out.join("vault.dhv"), b"DHV1Wchange").unwrap();
        assert!(restore(&out, &copy).is_err());
        assert!(!copy.exists());
        let mut doc = document(&out.join(MANIFEST)).unwrap();
        doc["files"][0]["name"] = json!("../outside");
        doc.as_object_mut().unwrap().remove("manifest_sha256");
        doc["manifest_sha256"] = digest(&doc).into();
        fs::write(out.join(MANIFEST), doc.to_string()).unwrap();
        assert!(restore(&out, &copy).is_err());
        assert!(!copy.exists());
    }
    #[test]
    fn reject_bad_data_and_remove_partial_output() {
        let root = tempdir().unwrap();
        let p = root.path();
        let dst = p.join("out");
        for (name, data) in [
            ("vault.dhv", "bad"),
            ("device-groups.json", r#"{"group":{"a":1,"a":2}}"#),
            (
                "hub_connection.json",
                r#"{"url":"http://example.org","connect_on_startup":true}"#,
            ),
            ("usb-input.sqlite3", "bad"),
        ] {
            let source = p.join(name);
            fs::write(&source, data).unwrap();
            assert!(snapshot(p, &dst, None).is_err());
            assert!(!dst.exists());
            fs::remove_file(source).unwrap();
        }
    }
    #[cfg(unix)]
    #[test]
    fn reject_symlink_sources() {
        let root = tempdir().unwrap();
        let p = root.path();
        fs::write(p.join("file"), "{}").unwrap();
        std::os::unix::fs::symlink(p.join("file"), p.join("device-aliases.json")).unwrap();
        assert!(snapshot(p, &p.join("out"), None).is_err());
    }
}
