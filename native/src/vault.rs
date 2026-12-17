//! Read-only access to DroidHub Desktop vault metadata.
//!
//! The encrypted vault file format is shared with desktop/vault_store.py.
//! Only entry metadata (id, title and the Russian folder label) is returned;
//! account fields and proxy URLs never leave this module.

use serde_json::{Map, Value};
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use zeroize::{Zeroize, Zeroizing};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_TITLE: usize = 100;
const MAX_FIELD: usize = 8192;
const MAX_NOTES: usize = 16000;

const FOLDERS: [(&str, &str); 5] = [
    ("proxy", "Прокси"),
    ("youtube", "YouTube"),
    ("tiktok", "TikTok"),
    ("instagram", "Instagram"),
    ("google", "Google"),
];
const ENTRY_KEYS: [&str; 10] = [
    "id",
    "revision",
    "folder",
    "title",
    "login",
    "password",
    "recovery_email",
    "profile_url",
    "proxy_url",
    "notes",
];

#[cfg(not(any(windows, target_os = "macos")))]
const ERR_UNSUPPORTED: &str = "Шифрование хранилища доступно на macOS и Windows.";
const ERR_READ: &str = "Не удалось прочитать файл хранилища.";
const ERR_SIZE: &str = "Файл хранилища превышает допустимый размер.";
#[cfg(any(windows, target_os = "macos"))]
const ERR_FORMAT: &str = "Формат файла хранилища не распознан.";
#[cfg(target_os = "macos")]
const ERR_KEY: &str = "Ключ хранилища недоступен в Связке ключей macOS. Разрешите DroidHub доступ к ключу и повторите загрузку.";
#[cfg(target_os = "macos")]
const ERR_DECRYPT: &str = "Не удалось расшифровать хранилище.";
#[cfg(windows)]
const ERR_WINDOWS: &str = "Защита хранилища Windows недоступна для текущего пользователя.";
const ERR_CORRUPT: &str = "Данные хранилища повреждены.";
const ERR_FOLDER_REVISION: &str = "Некорректная папка или версия записи.";
const ERR_ID: &str = "Некорректный ID записи.";
const ERR_FIELD: &str = "Проверьте длину полей и уберите переносы строк.";
const ERR_TITLE: &str = "Введите название записи.";
const ERR_NOTES: &str = "Проверьте длину заметки.";
const ERR_PROXY: &str = "Введите ссылку на прокси или адрес host:port.";
const ERR_LOGIN: &str = "Введите логин или email аккаунта.";

struct Entry {
    id: String,
    title: String,
    folder: String,
}

/// Returns `{"entries": [{"id", "title", "folder"}]}` for the encrypted vault.
pub fn list(path: &Path) -> Result<Value, String> {
    ensure_supported()?;

    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(serde_json::json!({ "entries": [] }));
        }
        Err(_) => return Err(ERR_READ.to_string()),
    };
    let mut raw = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| ERR_READ.to_string())?;
    let raw = Zeroizing::new(raw);
    if raw.len() > MAX_BYTES {
        return Err(ERR_SIZE.to_string());
    }

    let plaintext = Zeroizing::new(unseal(&raw)?);
    if plaintext.len() > MAX_BYTES {
        return Err(ERR_SIZE.to_string());
    }
    let entries = parse_archive(&plaintext)?;
    Ok(build_metadata(entries))
}

#[cfg(any(target_os = "macos", windows))]
fn ensure_supported() -> Result<(), String> {
    Ok(())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn ensure_supported() -> Result<(), String> {
    Err(ERR_UNSUPPORTED.to_string())
}

#[cfg(target_os = "macos")]
fn unseal(data: &[u8]) -> Result<Vec<u8>, String> {
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use aes_gcm::{Aes256Gcm, Nonce};
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use security_framework::passwords::{generic_password, PasswordOptions};

    const HEADER: &[u8; 5] = b"DHV1M";
    const KEYCHAIN_SERVICE: &str = "site.molokohub.droidhub.desktop.vault";
    const KEYCHAIN_ACCOUNT: &str = "vault-master-key";

    if data.len() < 33 || !data.starts_with(HEADER) {
        return Err(ERR_FORMAT.to_string());
    }

    let saved = generic_password(PasswordOptions::new_generic_password(
        KEYCHAIN_SERVICE,
        KEYCHAIN_ACCOUNT,
    ))
    .map_err(|_| ERR_KEY.to_string())?;
    let saved = Zeroizing::new(saved);
    if saved.len() > 128 {
        return Err(ERR_KEY.to_string());
    }
    let decoded = STANDARD
        .decode(saved.as_slice())
        .map_err(|_| ERR_KEY.to_string())?;
    let key = Zeroizing::new(decoded);
    if key.len() != 32 {
        return Err(ERR_KEY.to_string());
    }

    let cipher = Aes256Gcm::new_from_slice(key.as_slice()).map_err(|_| ERR_KEY.to_string())?;
    let nonce = Nonce::from_slice(&data[5..17]);
    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &data[17..],
                aad: HEADER,
            },
        )
        .map_err(|_| ERR_DECRYPT.to_string())
}

#[cfg(windows)]
fn unseal(data: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    const HEADER: &[u8; 5] = b"DHV1W";

    if !data.starts_with(HEADER) {
        return Err(ERR_FORMAT.to_string());
    }
    let payload = &data[HEADER.len()..];
    if payload.is_empty() || payload.len() > u32::MAX as usize {
        return Err(ERR_WINDOWS.to_string());
    }

    let mut input = Zeroizing::new(payload.to_vec());
    let input_blob = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptUnprotectData(
            &input_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };

    let mut result = Vec::new();
    let mut failure = ok == 0;
    if !failure {
        if output.cbData as usize > MAX_BYTES {
            failure = true;
        } else if output.cbData > 0 {
            if output.pbData.is_null() {
                failure = true;
            } else {
                let bytes =
                    unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) };
                result.extend_from_slice(bytes);
            }
        }
    }
    if !output.pbData.is_null() {
        unsafe {
            std::ptr::write_bytes(output.pbData, 0, output.cbData as usize);
            LocalFree(output.pbData.cast());
        }
    }
    if failure {
        return Err(if output.cbData as usize > MAX_BYTES {
            ERR_SIZE.to_string()
        } else {
            ERR_WINDOWS.to_string()
        });
    }
    Ok(result)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn unseal(_data: &[u8]) -> Result<Vec<u8>, String> {
    Err(ERR_UNSUPPORTED.to_string())
}

fn parse_archive(raw: &[u8]) -> Result<Vec<Entry>, String> {
    let mut archive: Value = serde_json::from_slice(raw).map_err(|_| ERR_CORRUPT.to_string())?;
    let parsed = parse_archive_value(&archive);
    zeroize_json(&mut archive);
    parsed
}

fn parse_archive_value(archive: &Value) -> Result<Vec<Entry>, String> {
    let object = archive.as_object().ok_or_else(|| ERR_CORRUPT.to_string())?;
    let version_ok =
        matches!(object.get("version"), Some(Value::Number(n)) if n.as_i64() == Some(1));
    if !version_ok {
        return Err(ERR_CORRUPT.to_string());
    }
    let rows = object
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| ERR_CORRUPT.to_string())?;

    let mut entries = Vec::with_capacity(rows.len());
    let mut seen = HashSet::with_capacity(rows.len());
    for row in rows {
        let map = row.as_object().ok_or_else(|| ERR_CORRUPT.to_string())?;
        if map.keys().any(|key| !ENTRY_KEYS.contains(&key.as_str())) {
            return Err(ERR_CORRUPT.to_string());
        }
        if ["id", "revision", "folder", "title"]
            .iter()
            .any(|key| !map.contains_key(*key))
        {
            return Err(ERR_CORRUPT.to_string());
        }

        let revision_ok = match map.get("revision") {
            Some(Value::Number(number)) => match number.as_i64() {
                Some(value) => value >= 1,
                None => number.as_u64().is_some_and(|value| value >= 1),
            },
            _ => false,
        };
        let folder = match map.get("folder").and_then(Value::as_str) {
            Some(folder) if is_folder(folder) => folder,
            _ => return Err(ERR_FOLDER_REVISION.to_string()),
        };
        if !revision_ok {
            return Err(ERR_FOLDER_REVISION.to_string());
        }

        let id = map
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ERR_CORRUPT.to_string())?;
        if id.len() != 32
            || !id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(ERR_ID.to_string());
        }

        let title = map
            .get("title")
            .and_then(Value::as_str)
            .ok_or_else(|| ERR_FIELD.to_string())?;
        if !valid_field(title, MAX_TITLE) {
            return Err(ERR_FIELD.to_string());
        }
        for key in [
            "login",
            "password",
            "recovery_email",
            "profile_url",
            "proxy_url",
        ] {
            let value = optional_text(map, key)?;
            if !valid_field(value, MAX_FIELD) {
                return Err(ERR_FIELD.to_string());
            }
        }
        if title.trim().is_empty() {
            return Err(ERR_TITLE.to_string());
        }

        let notes = match map.get("notes") {
            None => "",
            Some(Value::String(notes)) => notes.as_str(),
            Some(_) => return Err(ERR_NOTES.to_string()),
        };
        if notes.chars().count() > MAX_NOTES || notes.contains('\0') {
            return Err(ERR_NOTES.to_string());
        }

        let login = optional_text(map, "login")?;
        let proxy_url = optional_text(map, "proxy_url")?;
        if folder == "proxy" {
            if !valid_proxy_value(proxy_url) {
                return Err(ERR_PROXY.to_string());
            }
        } else if login.trim().is_empty() {
            return Err(ERR_LOGIN.to_string());
        }

        if !seen.insert(id.to_string()) {
            return Err(ERR_CORRUPT.to_string());
        }
        entries.push(Entry {
            id: id.to_string(),
            title: title.to_string(),
            folder: folder.to_string(),
        });
    }
    Ok(entries)
}

fn optional_text<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    match map.get(key) {
        None => Ok(""),
        Some(Value::String(value)) => Ok(value.as_str()),
        Some(_) => Err(ERR_FIELD.to_string()),
    }
}

fn is_folder(folder: &str) -> bool {
    FOLDERS.iter().any(|(key, _)| *key == folder)
}

fn valid_field(value: &str, limit: usize) -> bool {
    value.chars().count() <= limit && (value.is_empty() || printable(value))
}

fn printable(value: &str) -> bool {
    value.chars().all(|ch| {
        if ch == ' ' {
            return true;
        }
        if ch.is_control() || ch.is_whitespace() {
            return false;
        }
        !matches!(
            ch,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{FEFF}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E000}'..='\u{F8FF}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
                | '\u{F0000}'..='\u{FFFFD}'
                | '\u{100000}'..='\u{10FFFD}'
        )
    })
}

fn valid_proxy_value(value: &str) -> bool {
    has_uri(value) || valid_proxy_endpoint(value)
}

fn has_uri(value: &str) -> bool {
    let Some((scheme, rest)) = value.split_once(':') else {
        return false;
    };
    let mut scheme_chars = scheme.chars();
    let Some(first) = scheme_chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic()
        || !scheme_chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    {
        return false;
    }
    let Some(after) = rest.strip_prefix("//") else {
        return false;
    };
    let netloc = after.split(['/', '?', '#']).next().unwrap_or("");
    if netloc.is_empty() {
        return false;
    }
    valid_netloc_brackets(netloc)
}

fn valid_netloc_brackets(netloc: &str) -> bool {
    let opens = netloc.matches('[').count();
    let closes = netloc.matches(']').count();
    if opens == 0 && closes == 0 {
        return true;
    }
    if opens != 1 || closes != 1 {
        return false;
    }
    match (netloc.find('['), netloc.find(']')) {
        (Some(open), Some(close)) => open < close,
        _ => false,
    }
}

fn valid_proxy_endpoint(endpoint: &str) -> bool {
    if endpoint.is_empty() || endpoint.chars().count() > 259 {
        return false;
    }
    let Some((host, port)) = endpoint.rsplit_once(':') else {
        return false;
    };
    if host.is_empty() || host.chars().count() > 253 {
        return false;
    }
    let port_bytes = port.as_bytes();
    if port_bytes.is_empty()
        || port_bytes.len() > 5
        || port_bytes[0] == b'0'
        || !port_bytes.iter().all(u8::is_ascii_digit)
    {
        return false;
    }
    let Ok(port) = port.parse::<u32>() else {
        return false;
    };
    if port > 65535 {
        return false;
    }
    if host.chars().all(|ch| ch.is_ascii_digit() || ch == '.') {
        return valid_ipv4(host);
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels
        .last()
        .is_some_and(|label| !label.is_empty() && label.chars().all(|ch| ch.is_ascii_digit()))
    {
        return false;
    }
    labels.iter().all(|label| valid_dns_label(label))
}

fn valid_ipv4(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.len() <= 3
                && part.bytes().all(|b| b.is_ascii_digit())
                && !(part.len() > 1 && part.starts_with('0'))
                && part.parse::<u16>().is_ok_and(|value| value <= 255)
        })
}

fn valid_dns_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return false;
    }
    let alnum = |b: u8| b.is_ascii_alphanumeric();
    alnum(bytes[0])
        && alnum(bytes[bytes.len() - 1])
        && bytes.iter().all(|b| alnum(*b) || *b == b'-')
}

fn build_metadata(entries: Vec<Entry>) -> Value {
    let mut output = Vec::new();
    for (key, label) in FOLDERS {
        let mut group: Vec<&Entry> = entries.iter().filter(|entry| entry.folder == key).collect();
        group.sort_by_cached_key(|entry| (entry.title.to_lowercase(), entry.id.clone()));
        for entry in group {
            output.push(serde_json::json!({
                "id": &entry.id,
                "title": &entry.title,
                "folder": label,
            }));
        }
    }
    serde_json::json!({ "entries": output })
}

fn zeroize_json(value: &mut Value) {
    match value {
        Value::String(text) => text.zeroize(),
        Value::Array(items) => {
            for item in items {
                zeroize_json(item);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                zeroize_json(item);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID_1: &str = "0123456789abcdef0123456789abcdef";
    const ID_2: &str = "fedcba9876543210fedcba9876543210";
    const ID_3: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const ID_4: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const ID_5: &str = "cccccccccccccccccccccccccccccccc";

    fn fixture(rows: &str) -> Vec<u8> {
        format!(r#"{{"version":1,"entries":[{rows}]}}"#).into_bytes()
    }

    fn row(id: &str, folder: &str, title: &str, extra: &str) -> String {
        format!(r#"{{"id":"{id}","revision":1,"folder":"{folder}","title":"{title}"{extra}}}"#)
    }

    #[test]
    fn fixture_groups_and_hides_secrets() {
        let rows = [
            row(
                ID_1,
                "google",
                "Beta",
                r#","login":"beta@example.test","password":"secret-password-1""#,
            ),
            row(ID_2, "google", "alpha", r#","login":"alpha@example.test""#),
            row(
                ID_3,
                "proxy",
                "Прокси дом",
                r#","proxy_url":"http://user:proxy-secret@proxy.example.test:8080""#,
            ),
            row(
                ID_4,
                "youtube",
                "Канал",
                r#","login":"owner@example.test","recovery_email":"r@example.test","notes":"строка 1\nстрока 2""#,
            ),
            row(ID_5, "instagram", "Фото", r#","login":"photo@example.test""#),
        ]
        .join(",");
        let entries = parse_archive(&fixture(&rows)).unwrap();
        let result = build_metadata(entries);
        assert_eq!(
            result,
            serde_json::json!({
                "entries": [
                    {"id": ID_3, "title": "Прокси дом", "folder": "Прокси"},
                    {"id": ID_4, "title": "Канал", "folder": "YouTube"},
                    {"id": ID_5, "title": "Фото", "folder": "Instagram"},
                    {"id": ID_2, "title": "alpha", "folder": "Google"},
                    {"id": ID_1, "title": "Beta", "folder": "Google"},
                ]
            })
        );
        let encoded = serde_json::to_string(&result).unwrap();
        for secret in [
            "secret-password-1",
            "proxy-secret",
            "owner@example.test",
            "alpha@example.test",
            "строка 2",
        ] {
            assert!(!encoded.contains(secret));
        }
    }

    #[test]
    fn fixture_accepts_valid_proxy_forms_and_empty_optional_fields() {
        let rows = [
            row(
                ID_1,
                "proxy",
                "Endpoint",
                r#","proxy_url":"proxy.example.test:3128""#,
            ),
            row(ID_2, "proxy", "IPv4", r#","proxy_url":"192.168.1.20:8080""#),
            row(
                ID_3,
                "proxy",
                "Vless",
                r#","proxy_url":"vless://token@proxy.example.test:443""#,
            ),
            row(ID_4, "tiktok", "Account", r#","login":"user@example.test""#),
        ]
        .join(",");
        let entries = parse_archive(&fixture(&rows)).unwrap();
        assert_eq!(entries.len(), 4);
    }

    #[test]
    fn malformed_archives_fail_closed() {
        for raw in [
            b"".to_vec(),
            b"not json".to_vec(),
            br#"[]"#.to_vec(),
            br#"{}"#.to_vec(),
            br#"{"version":2,"entries":[]}"#.to_vec(),
            br#"{"version":true,"entries":[]}"#.to_vec(),
            br#"{"version":"1","entries":[]}"#.to_vec(),
            br#"{"version":1}"#.to_vec(),
            br#"{"version":1,"entries":{}}"#.to_vec(),
            br#"{"version":1,"entries":[null]}"#.to_vec(),
            fixture(r#"{"id":"0123456789abcdef0123456789abcdef","revision":1,"folder":"google"}"#),
            fixture(r#"{"revision":1,"folder":"google","title":"A"}"#),
            fixture(r#"{"id":"0123456789abcdef0123456789abcdef","folder":"google","title":"A"}"#),
            fixture(r#"{"id":"0123456789abcdef0123456789abcdef","revision":1,"title":"A"}"#),
            fixture(&row(ID_1, "google", "A", r#","unknown":"x""#)),
        ] {
            assert_eq!(
                parse_archive(&raw).err().as_deref(),
                Some(ERR_CORRUPT),
                "raw={:?}",
                String::from_utf8_lossy(&raw)
            );
        }
    }

    #[test]
    fn malformed_entries_fail_closed() {
        let too_long_title = "я".repeat(MAX_TITLE + 1);
        let too_long_login = "x".repeat(MAX_FIELD + 1);
        let too_long_notes = "x".repeat(MAX_NOTES + 1);
        let cases: Vec<(String, &str)> = vec![
            (
                row(
                    "ABCDEF0123456789abcdef0123456789",
                    "google",
                    "A",
                    r#","login":"a""#,
                ),
                ERR_ID,
            ),
            (row("0123", "google", "A", r#","login":"a""#), ERR_ID),
            (
                row(ID_1, "unknown", "A", r#","login":"a""#),
                ERR_FOLDER_REVISION,
            ),
            (
                row(ID_1, "google", "A", r#","login":"a""#)
                    .replace("\"revision\":1", "\"revision\":0"),
                ERR_FOLDER_REVISION,
            ),
            (
                row(ID_1, "google", "A", r#","login":"a""#)
                    .replace("\"revision\":1", "\"revision\":true"),
                ERR_FOLDER_REVISION,
            ),
            (
                row(ID_1, "google", "A", r#","login":"a""#)
                    .replace("\"revision\":1", "\"revision\":\"1\""),
                ERR_FOLDER_REVISION,
            ),
            (row(ID_1, "google", "", r#","login":"a""#), ERR_TITLE),
            (row(ID_1, "google", "   ", r#","login":"a""#), ERR_TITLE),
            (row(ID_1, "google", r#"A\nB"#, r#","login":"a""#), ERR_FIELD),
            (
                row(ID_1, "google", r#"A\u0007B"#, r#","login":"a""#),
                ERR_FIELD,
            ),
            (
                row(ID_1, "google", &too_long_title, r#","login":"a""#),
                ERR_FIELD,
            ),
            (
                row(ID_1, "google", "A", r#","login":"a","password":42"#),
                ERR_FIELD,
            ),
            (
                row(
                    ID_1,
                    "google",
                    "A",
                    &format!(r#","login":"{}""#, too_long_login),
                ),
                ERR_FIELD,
            ),
            (
                row(
                    ID_1,
                    "google",
                    "A",
                    r#","login":"a","notes":"bad\u0000note""#,
                ),
                ERR_NOTES,
            ),
            (
                row(
                    ID_1,
                    "google",
                    "A",
                    &format!(r#","login":"a","notes":"{}""#, too_long_notes),
                ),
                ERR_NOTES,
            ),
            (
                row(ID_1, "google", "A", r#","login":"a","notes":7"#),
                ERR_NOTES,
            ),
            (row(ID_1, "google", "A", ""), ERR_LOGIN),
            (row(ID_1, "google", "A", r#","login":"   ""#), ERR_LOGIN),
            (
                row(ID_1, "proxy", "P", r#","proxy_url":"bad\nproxy""#),
                ERR_FIELD,
            ),
            (
                row(ID_1, "proxy", "P", r#","proxy_url":"not a proxy""#),
                ERR_PROXY,
            ),
            (
                row(ID_1, "proxy", "P", r#","proxy_url":"host:0""#),
                ERR_PROXY,
            ),
            (
                row(ID_1, "proxy", "P", r#","proxy_url":"host:70000""#),
                ERR_PROXY,
            ),
            (
                row(ID_1, "proxy", "P", r#","proxy_url":"1.2.3.999:80""#),
                ERR_PROXY,
            ),
            (
                row(ID_1, "proxy", "P", r#","proxy_url":"http://[bad:80""#),
                ERR_PROXY,
            ),
        ];
        for (entry, expected) in cases {
            let raw = fixture(&entry);
            assert_eq!(
                parse_archive(&raw).err().as_deref(),
                Some(expected),
                "entry={entry}"
            );
        }
    }

    #[test]
    fn duplicate_ids_fail_closed() {
        let rows = [
            row(ID_1, "google", "A", r#","login":"a""#),
            row(ID_1, "youtube", "B", r#","login":"b""#),
        ]
        .join(",");
        assert_eq!(
            parse_archive(&fixture(&rows)).err().as_deref(),
            Some(ERR_CORRUPT)
        );
    }

    #[test]
    fn archive_strings_are_zeroized() {
        let mut value = serde_json::json!({"nested": ["secret", {"password": "hidden"}]});
        zeroize_json(&mut value);
        assert_eq!(value, serde_json::json!({"nested": ["", {"password": ""}]}));
    }
}

#[path = "vault_edit.rs"]
mod edit;
pub use edit::{delete, get, save, save_and_select, DemoVault};

#[cfg(feature = "eframe")]
pub use edit::proxy_choices;
