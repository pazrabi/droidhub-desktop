use serde_json::Value;
use std::{collections::BTreeSet, path::Path, time::Duration};
use url::Url;
type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "Некорректный список устройств Hub";
pub const LIMIT: u64 = 2 * 1024 * 1024;
pub fn endpoint(input: &str) -> Result<Url> {
    let bad = "Укажите HTTPS-адрес Hub без логина, параметров и фрагмента";
    let raw = input.trim();
    let authority = raw
        .split_once("://")
        .ok_or(bad)?
        .1
        .split('/')
        .next()
        .unwrap();
    if authority.is_empty()
        || authority.ends_with(':')
        || authority.contains('@')
        || raw.contains(['?', '#', '\\'])
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(bad);
    }
    let mut url = Url::parse(raw).map_err(|_| bad)?;
    if url.port() == Some(0)
        || !(url.scheme() == "https"
            || url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
    {
        return Err(bad);
    }
    let path = url.path().trim_end_matches('/');
    let suffix = if path.ends_with("/api/devices") {
        ""
    } else if path.ends_with("/api") {
        "/devices"
    } else {
        "/api/devices"
    };
    url.set_path(&format!("{path}{suffix}"));
    Ok(url)
}
pub fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.trim() == s
        && s.chars().count() <= 256
        && !s.chars().any(char::is_control)
        && !s.contains("://")
        && !["bearer ", "basic ", "token "]
            .iter()
            .any(|prefix| s.to_ascii_lowercase().starts_with(prefix))
}
#[derive(Debug)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub online: bool,
    pub battery: String,
    pub temp: String,
    pub screen: &'static str,
    pub route: &'static str,
}
pub fn parse(bytes: &[u8]) -> Result<Vec<Row>> {
    if bytes.len() > LIMIT as usize {
        return Err(INVALID);
    }
    let data: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let mut ids = BTreeSet::new();
    let mut rows = Vec::new();
    for d in data.as_array().ok_or(INVALID)? {
        let id = match &d["id"] {
            Value::String(s) => s.clone(),
            Value::Number(n) if n.is_u64() => n.to_string(),
            _ => return Err(INVALID),
        };
        if !valid(&id) || !ids.insert(id.clone()) {
            return Err(INVALID);
        }
        let number = |key: &str| {
            d[key]
                .as_f64()
                .or_else(|| d[key].as_str()?.parse().ok())
                .filter(|v| v.is_finite())
        };
        let route = match d["transport"].as_str() {
            Some("usb") => "USB",
            Some("tailscale") => "Tailscale",
            Some("offline") => "Офлайн",
            _ => "—",
        };
        let name = d["name"]
            .as_str()
            .filter(|s| valid(s))
            .unwrap_or(&id)
            .to_owned();
        rows.push(Row {
            id,
            name,
            online: d["online"] == true || route == "USB",
            battery: number("battery")
                .filter(|v| (0.0..=100.0).contains(v))
                .map(|n| format!("{n:.0}%{}", if d["charging"] == true { " ⚡" } else { "" }))
                .unwrap_or("—".into()),
            temp: number("temperature")
                .map(|n| format!("{n:.1} °C"))
                .unwrap_or("—".into()),
            screen: match d["screen_on"].as_bool() {
                Some(true) => "Вкл.",
                Some(false) => "Выкл.",
                None => "—",
            },
            route,
        });
    }
    Ok(rows)
}
pub fn agent() -> ureq::Agent {
    let builder = ureq::Agent::config_builder();
    #[cfg(any(windows, target_os = "macos"))]
    let builder = builder.tls_config(
        ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build(),
    );
    builder
        .timeout_global(Some(Duration::from_secs(10)))
        .max_redirects(0)
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into()
}
pub fn fetch(url: &Url, token: &str) -> Result<Vec<Row>> {
    if token.is_empty() || !token.bytes().all(|c| c.is_ascii_graphic()) {
        return Err("Проверьте токен Hub");
    }
    let agent = agent();
    let mut response = agent
        .get(url.as_str())
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .call()
        .map_err(|_| "Не удалось подключиться к Hub. Проверьте адрес и сертификат.")?;
    match response.status().as_u16() {
        200 => {}
        401 | 403 => return Err("Hub отклонил токен"),
        404 => return Err("Hub не нашёл /api/devices"),
        300..=399 => return Err("Перенаправление Hub запрещено"),
        _ => return Err("Сервер Hub вернул ошибку"),
    }
    let bytes = response
        .body_mut()
        .with_config()
        .limit(LIMIT)
        .read_to_vec()
        .map_err(|_| "Ошибка чтения Hub или ответ больше 2 МиБ")?;
    parse(&bytes)
}

pub mod startup {
    use super::{endpoint, Path};
    pub fn save(
        dir: &Path,
        value: Option<&str>,
        write: impl FnOnce(Option<&str>) -> Result<()>,
    ) -> Result<()> {
        std::fs::create_dir_all(dir).map_err(|_| ERROR)?;
        let guard = std::fs::File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dir.join("native-hub.lock"))
            .map_err(|_| ERROR)?;
        guard.try_lock().map_err(|_| ERROR)?;
        let flag = dir.join("native-hub.enabled");
        match std::fs::remove_file(&flag) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ERROR),
        }
        write(value)?;
        if value.is_some() {
            std::fs::File::create_new(flag).map_err(|_| ERROR)?;
        }
        Ok(())
    }

    use zeroize::Zeroizing;
    type Secret = Zeroizing<String>;
    pub type Pair = (String, Secret);
    type Result<T> = std::result::Result<T, &'static str>;
    const ERROR: &str = "Не удалось обновить настройки автоподключения Hub";
    const INVALID: &str = "Сохранённое подключение Hub недоступно. Подключитесь вручную.";
    pub fn encode(address: &str, token: &str) -> Result<Secret> {
        let url = endpoint(address)?;
        if url.scheme() != "https"
            || token.is_empty()
            || token.len() > 1800
            || !token.bytes().all(|c| c.is_ascii_graphic())
        {
            return Err(INVALID);
        }
        Ok(Zeroizing::new(format!("{url}\n{token}")))
    }

    pub fn decode(value: &str) -> Result<Pair> {
        let (address, token) = value.split_once('\n').ok_or(INVALID)?;
        if encode(address, token)?.as_str() != value {
            return Err(INVALID);
        }
        Ok((address.into(), Zeroizing::new(token.into())))
    }
    #[cfg(any(windows, target_os = "macos"))]
    fn key() -> Result<keyring::Entry> {
        keyring::Entry::new("site.molokohub.droidhub.native.hub", "verified-inventory")
            .map_err(|_| ERROR)
    }
    #[cfg(any(windows, target_os = "macos"))]
    pub fn read() -> Result<Pair> {
        let v = Zeroizing::new(key()?.get_password().map_err(|_| INVALID)?);
        decode(&v)
    }
    #[cfg(any(windows, target_os = "macos"))]
    pub fn store(value: Option<&str>) -> Result<()> {
        let key = key()?;
        match value {
            Some(s) => key.set_password(s).map_err(|_| ERROR),
            None => match key.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                _ => Err(ERROR),
            },
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn read() -> Result<Pair> {
        Err(INVALID)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn store(_: Option<&str>) -> Result<()> {
        Err(ERROR)
    }
}
pub fn preflight(dir: &Path, quiet: bool) -> std::result::Result<usize, u8> {
    if !dir.join("native-hub.enabled").is_file() {
        return Err(2);
    }
    let (address, token) = if quiet {
        background_read(startup::read)
    } else {
        startup::read()
    }
    .map_err(|_| 3u8)?;
    let url = endpoint(&address).map_err(|_| 3u8)?;
    fetch(&url, &token).map(|rows| rows.len()).map_err(|_| 4)
}

// Keep the no-prompt interval limited to the credential read.
pub(crate) fn background_read<T>(read: impl FnOnce() -> Result<T>) -> Result<T> {
    #[cfg(target_os = "macos")]
    let _guard = {
        use security_framework::os::macos::keychain::SecKeychain;
        let err = "Не удалось отключить запросы Связки ключей";
        if SecKeychain::user_interaction_allowed().map_err(|_| err)? {
            Some(SecKeychain::disable_user_interaction().map_err(|_| err)?)
        } else {
            None
        }
    };
    read()
}

pub fn provision(dir: &Path, input: impl std::io::BufRead) -> Result<usize> {
    use std::io::BufRead;
    let mut token = zeroize::Zeroizing::new(String::new());
    input
        .take(4097)
        .read_line(&mut token)
        .map_err(|_| "Ожидается токен Hub через stdin")?;
    let url = endpoint("https://droidhub.molokohub.site")?;
    let value = startup::encode(url.as_str(), token.trim())?;
    if token.len() > 4096 || !cfg!(any(windows, target_os = "macos")) {
        return Err("Проверьте токен и доступность системного хранилища");
    }
    let rows = fetch(&url, token.trim())?;
    startup::save(dir, Some(&value), startup::store)?;
    Ok(rows.len())
}
