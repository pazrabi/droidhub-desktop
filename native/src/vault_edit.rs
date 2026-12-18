use super::*;
use serde_json::json;
use std::io::Write;

const CHANGED: &str = "Запись изменилась. Откройте её заново.";
const WRITE: &str = "Не удалось записать хранилище.";
struct Archive(Value);
impl Drop for Archive {
    fn drop(&mut self) {
        zeroize_json(&mut self.0);
    }
}

fn archive(path: &Path) -> Result<Archive, String> {
    ensure_supported()?;
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Archive(json!({"version":1,"entries":[]})))
        }
        Err(_) => return Err(ERR_READ.into()),
    };
    let mut raw = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| ERR_READ)?;
    if raw.len() > MAX_BYTES {
        return Err(ERR_SIZE.into());
    }
    let plain = Zeroizing::new(unseal(&raw)?);
    let doc = Archive(serde_json::from_slice(&plain).map_err(|_| ERR_CORRUPT)?);
    parse_archive_value(&doc.0)?;
    Ok(doc)
}

pub fn get(path: &Path, id: &str) -> Result<Value, String> {
    let doc = archive(path)?;
    doc.0["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == id)
        .cloned()
        .ok_or_else(|| CHANGED.into())
}

fn modify(doc: &mut Value, row: &Value, remove: bool) -> Result<String, String> {
    let rows = doc["entries"].as_array_mut().ok_or(ERR_CORRUPT)?;
    if !row.is_object() {
        return Err(ERR_CORRUPT.into());
    }
    let saved_id;
    if let Some(id) = row.get("id") {
        saved_id = id.as_str().ok_or(ERR_CORRUPT)?.to_owned();
        let i = rows.iter().position(|v| v["id"] == *id).ok_or(CHANGED)?;
        let rev = rows[i]["revision"].as_u64().ok_or(ERR_CORRUPT)?;
        if row["revision"].as_u64() != Some(rev) {
            return Err(CHANGED.into());
        }
        if remove {
            zeroize_json(&mut rows.remove(i));
        } else {
            if rows[i]["folder"] != row["folder"] {
                return Err(ERR_FOLDER_REVISION.into());
            }
            for (k, v) in row.as_object().unwrap() {
                zeroize_json(&mut rows[i][k]);
                rows[i][k] = v.clone();
            }
            rows[i]["revision"] = json!(rev.checked_add(1).ok_or(ERR_CORRUPT)?);
        }
    } else {
        if remove || row.get("revision").is_some() {
            return Err(CHANGED.into());
        }
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| WRITE)?;
        let mut new = row.clone();
        saved_id = format!("{:032x}", u128::from_be_bytes(bytes));
        new["id"] = json!(saved_id);
        new["revision"] = json!(1);
        rows.push(new);
    }
    parse_archive_value(doc)?;
    Ok(saved_id)
}

/// Temporary archive for the demo window. No filesystem or OS key store.
pub struct DemoVault {
    doc: Archive,
}

impl Default for DemoVault {
    fn default() -> Self {
        Self {
            doc: Archive(json!({"version":1,"entries":[]})),
        }
    }
}

impl DemoVault {
    pub fn list(&self) -> Result<Value, String> {
        parse_archive_value(&self.doc.0).map(build_metadata)
    }

    pub fn get(&self, id: &str) -> Result<Value, String> {
        self.doc.0["entries"]
            .as_array()
            .ok_or(ERR_CORRUPT)?
            .iter()
            .find(|row| row["id"] == id)
            .cloned()
            .ok_or_else(|| CHANGED.into())
    }

    pub fn save(&mut self, row: &Value) -> Result<String, String> {
        self.change(row, false)
    }

    pub fn delete(&mut self, id: &str, revision: u64) -> Result<(), String> {
        self.change(&json!({"id":id,"revision":revision}), true)
            .map(drop)
    }

    fn change(&mut self, row: &Value, remove: bool) -> Result<String, String> {
        // modify validates the entire document after mutation. Discard failed edits.
        let mut next = Archive(self.doc.0.clone());
        let id = modify(&mut next.0, row, remove)?;
        let bytes = Zeroizing::new(serde_json::to_vec(&next.0).map_err(|_| WRITE)?);
        if bytes.len() > MAX_BYTES {
            return Err(ERR_SIZE.into());
        }
        self.doc = next;
        Ok(id)
    }
}

fn edit(path: &Path, row: &Value, remove: bool) -> Result<String, String> {
    ensure_supported()?;
    let dir = path.parent().ok_or(WRITE)?;
    std::fs::create_dir_all(dir).map_err(|_| WRITE)?;
    let guard = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))
        .map_err(|_| WRITE)?;
    guard.try_lock().map_err(|_| "Хранилище занято")?;
    let mut doc = archive(path)?;
    let saved_id = modify(&mut doc.0, row, remove)?;
    let plain = Zeroizing::new(serde_json::to_vec(&doc.0).map_err(|_| WRITE)?);
    if plain.len() > MAX_BYTES {
        return Err(ERR_SIZE.into());
    }
    let data = seal(&plain, !path.try_exists().map_err(|_| WRITE)?)?;
    if data.len() > MAX_BYTES {
        return Err(ERR_SIZE.into());
    }
    let check = Zeroizing::new(unseal(&data)?);
    if *check != *plain {
        return Err(WRITE.into());
    }
    let mut out = tempfile::NamedTempFile::new_in(dir).map_err(|_| WRITE)?;
    out.write_all(&data).map_err(|_| WRITE)?;
    out.as_file().sync_all().map_err(|_| WRITE)?;
    out.persist(path).map_err(|_| WRITE)?;
    Ok(saved_id)
}
pub fn save(path: &Path, row: &Value) -> Result<(), String> {
    save_and_select(path, row).map(drop)
}
pub fn save_and_select(path: &Path, row: &Value) -> Result<String, String> {
    edit(path, row, false)
}
pub fn delete(path: &Path, id: &str, revision: u64) -> Result<(), String> {
    edit(path, &json!({"id":id,"revision":revision}), true).map(drop)
}

#[cfg(target_os = "macos")]
fn seal(data: &[u8], create: bool) -> Result<Vec<u8>, String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use security_framework::passwords::{get_generic_password, set_generic_password};
    const SERVICE: &str = "site.molokohub.droidhub.desktop.vault";
    const ACCOUNT: &str = "vault-master-key";
    let key = match get_generic_password(SERVICE, ACCOUNT) {
        Ok(bytes) => Zeroizing::new(
            STANDARD
                .decode(Zeroizing::new(bytes).as_slice())
                .map_err(|_| ERR_KEY)?,
        ),
        Err(e) if create && e.code() == -25300 => {
            let mut k = Zeroizing::new(vec![0u8; 32]);
            getrandom::fill(&mut k).map_err(|_| ERR_KEY)?;
            let encoded = Zeroizing::new(STANDARD.encode(k.as_slice()));
            set_generic_password(SERVICE, ACCOUNT, encoded.as_bytes()).map_err(|_| ERR_KEY)?;
            k
        }
        _ => return Err(ERR_KEY.into()),
    };
    encrypt(data, &key)
}
#[cfg(any(test, target_os = "macos"))]
fn encrypt(data: &[u8], key: &[u8]) -> Result<Vec<u8>, String> {
    use aes_gcm::{
        aead::{Aead, KeyInit, Payload},
        Aes256Gcm, Nonce,
    };
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).map_err(|_| WRITE)?;
    let mut out = b"DHV1M".to_vec();
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| WRITE)?;
    let body = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: data,
                aad: &out,
            },
        )
        .map_err(|_| WRITE)?;
    out.extend_from_slice(&nonce);
    out.extend(body);
    Ok(out)
}
#[cfg(windows)]
fn seal(data: &[u8], _: bool) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // DPAPI reads input synchronously and allocates output with LocalAlloc.
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if output.pbData.is_null() {
        return Err(WRITE.into());
    }
    let mut out = b"DHV1W".to_vec();
    if ok != 0 && output.cbData as usize <= MAX_BYTES {
        unsafe {
            out.extend_from_slice(std::slice::from_raw_parts(
                output.pbData,
                output.cbData as usize,
            ));
        }
    }
    unsafe {
        LocalFree(output.pbData.cast());
    }
    if out.len() == 5 {
        return Err(WRITE.into());
    }
    Ok(out)
}
#[cfg(not(any(windows, target_os = "macos")))]
fn seal(_: &[u8], _: bool) -> Result<Vec<u8>, String> {
    Err(ERR_UNSUPPORTED.into())
}

#[test]
fn revision_guard() {
    let mut doc = json!({"version":1,"entries":[]});
    let created = modify(
        &mut doc,
        &json!({"title":"Test","folder":"google","login":"a"}),
        false,
    )
    .unwrap();
    let row = doc["entries"][0].clone();
    assert_eq!(row["id"], created);
    assert_eq!(modify(&mut doc, &row, false).unwrap(), created);
    assert_eq!(doc["entries"][0]["revision"], 2);
    assert!(modify(&mut doc, &row, true).is_err());
    let current = doc["entries"][0].clone();
    modify(&mut doc, &current, true).unwrap();
    assert_eq!(doc["entries"], json!([]));
}
#[test]
fn mac_format() {
    use aes_gcm::{
        aead::{Aead, KeyInit, Payload},
        Aes256Gcm, Nonce,
    };
    let key = [42; 32];
    let data = encrypt(b"test", &key).unwrap();
    assert!(data.starts_with(b"DHV1M"));
    let c = Aes256Gcm::new_from_slice(&key).unwrap();
    assert_eq!(
        c.decrypt(
            Nonce::from_slice(&data[5..17]),
            Payload {
                msg: &data[17..],
                aad: b"DHV1M"
            }
        )
        .unwrap(),
        b"test"
    );
}

#[test]
fn partial_ui_edit_preserves_legacy_fields() {
    let mut doc = json!({"version":1,"entries":[]});
    modify(
        &mut doc,
        &json!({"folder":"google","title":"Test","login":"a","proxy_url":"example.org:8080"}),
        false,
    )
    .unwrap();
    let mut patch = json!({"id":doc["entries"][0]["id"],"revision":1,"folder":"google","title":"New","login":"b"});
    modify(&mut doc, &patch, false).unwrap();
    assert_eq!(doc["entries"][0]["proxy_url"], "example.org:8080");
    assert_eq!(doc["entries"][0]["login"], "b");
    patch["revision"] = json!(2);
    patch["folder"] = json!("youtube");
    assert!(modify(&mut doc, &patch, false).is_err());
    assert_eq!(doc["entries"][0]["folder"], "google");
}

#[cfg(feature = "eframe")]
fn proxy_value(raw: &str, vless: bool) -> Option<&str> {
    if vless {
        let uri = url::Url::parse(raw).ok()?;
        return (uri.scheme() == "vless"
            && !uri.username().is_empty()
            && uri.host_str().is_some()
            && uri.port().is_some_and(|p| p > 0))
        .then_some(raw);
    }
    let endpoint = match raw.split_once("://") {
        Some((scheme, value)) if scheme.eq_ignore_ascii_case("http") => {
            value.strip_suffix('/').unwrap_or(value)
        }
        Some(_) => return None,
        None => raw,
    };
    crate::network_profile::valid_endpoint(endpoint).then_some(endpoint)
}

#[cfg(feature = "eframe")]
pub fn proxy_choices(path: &Path, vless: bool) -> Result<Vec<(String, Zeroizing<String>)>, String> {
    let doc = archive(path)?;
    let mut choices: Vec<_> = doc.0["entries"]
        .as_array()
        .ok_or(ERR_CORRUPT)?
        .iter()
        .filter(|row| row["folder"] == "proxy")
        .filter_map(|row| {
            let value = proxy_value(row["proxy_url"].as_str()?, vless)?;
            Some((
                row["title"].as_str()?.to_owned(),
                Zeroizing::new(value.to_owned()),
            ))
        })
        .collect();
    choices.sort_by_cached_key(|(name, _)| name.to_lowercase());
    Ok(choices)
}

#[cfg(all(test, feature = "eframe"))]
#[test]
fn network_picker_only_accepts_matching_proxy_formats() {
    for v in [
        "example.org:80",
        "http://example.org:80/",
        "HTTP://example.org:80",
    ] {
        assert_eq!(proxy_value(v, false), Some("example.org:80"));
    }
    let uri = "vless://id@example.org:443?security=tls#profile";
    assert_eq!(proxy_value(uri, true), Some(uri));
    assert_eq!(proxy_value(uri, false), None);
    for v in [
        "http://user:pass@host:80",
        "http://host:80/path",
        "https://host:80",
        "host:0",
        "vless://host:443",
        "vless://id@host",
    ] {
        assert_eq!(proxy_value(v, false), None);
        assert_eq!(proxy_value(v, true), None);
    }
}
