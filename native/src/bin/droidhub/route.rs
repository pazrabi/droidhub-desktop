use droidhub_core::phone::{network_status, vpn_active};
use rusqlite::{params, Connection};

use std::{path::Path, time::Duration};
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, &'static str>;

const CHANGED: &str = "Настройки сети изменились во время проверки";

use droidhub_core::network_profile::{
    external, load, network_id, profile, proxy, valid_endpoint, vpn_owners, Exit, Profile, DB,
    V2BOX,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Level {
    Ok,
    Info,
    Warning,
    Error,
}
use Level::{Error, Info, Ok as Good, Warning};
#[derive(Debug, PartialEq)]
pub(super) struct Step {
    pub title: &'static str,
    pub level: Level,
    pub message: String,
}
#[derive(Default, Debug, PartialEq)]
pub(super) struct Report {
    pub steps: Vec<Step>,
    pub review_proxy: bool,
    pub review_dns: bool,
    pub confirmed_ip: Option<std::net::IpAddr>,
    pub exit_cc: String,
    pub exit_city: String,
    pub expected_country: String,
    pub country_mismatch: bool,
    pub mode: String,
    pub vpn_active: Option<bool>,
    pub vpn_is_v2box: bool,
    pub wifi_connected: Option<bool>,
    pub observed_proxy: bool,
    pub needs_v2box_connect: bool,
    pub needs_v2box_disconnect: bool,
    pub ip_probe_failed: bool,
}
impl Report {
    pub(super) fn add(&mut self, title: &'static str, level: Level, message: impl Into<String>) {
        self.steps.push(Step {
            title,
            level,
            message: message.into(),
        });
    }
    pub fn level(&self) -> Level {
        self.steps.iter().map(|s| s.level).max().unwrap_or(Info)
    }
    pub fn can_auto_repair(&self) -> bool {
        self.review_dns
            || self.review_proxy
            || self.needs_v2box_connect
            || self.needs_v2box_disconnect
            || self.country_mismatch
            || (self.ip_probe_failed && !self.mode.is_empty() && self.wifi_connected != Some(false))
    }
    pub fn failure(code: &'static str) -> Self {
        let (title, message) = match code {
            "USB_DISCONNECTED" => ("USB", "Телефон отключён. Проверьте кабель и питание хаба."),
            "USB_SESSION_CHANGED" => (
                "USB",
                "Подключение изменилось. Обновите Парк и выберите телефон заново.",
            ),
            "ADB_UNAUTHORIZED" => ("USB", "Подтвердите отладку по USB на телефоне."),
            "TIMEOUT" => ("ADB", "Телефон не ответил вовремя. Проверьте подключение."),
            "PROBE_FAILED" => ("ADB", "Не удалось прочитать параметры Android."),
            _ => ("Проверка", code),
        };
        let mut report = Self::default();
        report.add(title, Error, message);
        report
    }
    #[cfg(test)]
    fn contains(&self, needle: &str) -> bool {
        self.steps.iter().any(|s| s.message.contains(needle))
    }
}
fn compare(
    p: &Profile,
    observed: Option<&str>,
    vpn: Option<bool>,
    owner: Option<&str>,
) -> (Level, &'static str) {
    match p.mode.as_str() {
        "" if observed.is_some() => (
            Warning,
            "Привязки нет. В Android задан системный прокси. Сверьте его с настройками телефона.",
        ),
        "" => (Info, "Привязки нет"),
        "direct" if observed.is_some() => (
            Warning,
            "При прямом подключении задан HTTP-прокси. Проверьте его в разделе системного прокси.",
        ),
        "direct" if vpn == Some(true) => {
            (Warning, "Активен VPN. Проверьте его в настройках Android.")
        }
        "direct" if vpn == Some(false) => (Good, "Прямое подключение подтверждено"),
        "direct" => (Warning, "Нет данных о VPN"),
        "http_proxy" if !valid_endpoint(&p.endpoint) => {
            (Error, "В привязке укажите корректный адрес прокси.")
        }
        "http_proxy" if observed == Some(p.endpoint.as_str()) => {
            (Good, "Адрес HTTP-прокси совпадает")
        }
        "http_proxy" => (
            Error,
            "Адрес HTTP-прокси не совпадает. Сверьте привязку и настройки Android.",
        ),
        "vless_cascade" if vpn == Some(false) => {
            (Error, "VPN выключен. Проверьте подключение в V2Box.")
        }
        "vless_cascade" if vpn == Some(true) => {
            let owners = vpn_owners(owner);
            if owners.len() == 1 && owners.contains(V2BOX) {
                (Good, "VPN активен (V2Box)")
            } else if owners.len() == 1 {
                (Error, "Активно другое приложение VPN")
            } else {
                (Info, "VPN активен")
            }
        }
        _ => (
            Warning,
            "Профиль не подтверждён. Сверьте настройки на телефоне.",
        ),
    }
}
pub(super) fn country(actual: &str, wanted: &str) -> &'static str {
    country_result(actual, wanted).1
}
fn country_result(actual: &str, wanted: &str) -> (Level, &'static str) {
    let rule = wanted.trim().to_ascii_uppercase();
    if rule.is_empty() {
        return (Info, "Страна в профиле не указана");
    }
    let ok = if rule == "ANY_FOREIGN" {
        actual != "RU"
    } else if let Some(excluded) = rule.strip_prefix('!') {
        excluded.len() == 2 && actual != excluded
    } else {
        rule.split(',').any(|v| v.trim() == actual)
    };
    if ok {
        (Good, "Страна совпадает")
    } else {
        (Error, "Страна не совпадает")
    }
}
fn persist(
    path: &Path,
    s: &str,
    p: &Profile,
    exit: &Exit,
    vpn: Option<bool>,
    dns: &str,
    via_proxy: bool,
    checked: &str,
) -> Result<()> {
    let error = "Не удалось сохранить результат проверки";
    std::fs::create_dir_all(path.parent().ok_or(error)?).map_err(|_| error)?;
    let mut db = Connection::open(path).map_err(|_| error)?;
    db.busy_timeout(Duration::from_millis(250))
        .map_err(|_| error)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| error)?;
    let version: i64 = tx
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|_| DB)?;
    if !matches!(version, 0 | 1) {
        return Err("Неподдерживаемая версия базы сети");
    }
    if profile(&tx, s).map_err(|_| DB)? != *p {
        return Err(CHANGED);
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS phone_exit_states(
        serial TEXT PRIMARY KEY,exit_ip TEXT NOT NULL,country_code TEXT NOT NULL,
        country_name TEXT NOT NULL,city TEXT NOT NULL,isp TEXT NOT NULL,vpn_active INTEGER,
        http_proxy TEXT NOT NULL,private_dns_mode TEXT NOT NULL,wifi_ssid TEXT NOT NULL,
        probe_method TEXT NOT NULL,checked_at TEXT NOT NULL,last_error TEXT NOT NULL)",
    )
    .map_err(|_| error)?;
    let method = if via_proxy {
        "native_proxy_https:country-is"
    } else if exit.source == "ip-api" {
        "native_nc:ip-api"
    } else {
        "native_https:country-is"
    };
    let changed=tx.execute(
        "INSERT INTO phone_exit_states(serial,exit_ip,country_code,country_name,city,isp,
            vpn_active,http_proxy,private_dns_mode,wifi_ssid,probe_method,checked_at,last_error)
         VALUES(?1,?2,?3,?8,?9,?10,?4,'',?6,'',?7,?5,'')
         ON CONFLICT(serial) DO UPDATE SET exit_ip=excluded.exit_ip,country_code=excluded.country_code,
            country_name=excluded.country_name,city=excluded.city,isp=excluded.isp,vpn_active=excluded.vpn_active,http_proxy='',
            private_dns_mode=excluded.private_dns_mode,wifi_ssid='',probe_method=excluded.probe_method,
            checked_at=excluded.checked_at,last_error=''
         WHERE julianday(phone_exit_states.checked_at)<julianday(excluded.checked_at)
            OR phone_exit_states.checked_at=''",
        params![s,exit.ip.to_string(),exit.cc,vpn,checked,dns,method,exit.country_name,exit.city,exit.isp]
    ).map_err(|_|error)?;
    if changed != 1 {
        return Err("Уже есть более свежая проверка");
    }
    if tx
        .table_exists(None, "phone_route_observations")
        .map_err(|_| error)?
    {
        tx.execute("DELETE FROM phone_route_observations WHERE serial=?", [s])
            .map_err(|_| error)?;
    }
    tx.commit().map_err(|_| error)
}

#[derive(PartialEq, Eq)]
enum Wifi {
    Unknown,
    Disconnected,
    Connected(Option<String>),
}

fn quoted_name(value: &str) -> Option<String> {
    let mut chars = value.strip_prefix('"')?.strip_suffix('"')?.chars();
    let mut name = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return None,
            '\\' => {
                let next = chars.next()?;
                if !matches!(next, '"' | '\\') {
                    name.push('\\');
                }
                name.push(next);
            }
            _ => name.push(c),
        }
    }
    Some(name)
}

fn wifi_status(bytes: &[u8]) -> Wifi {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Wifi::Unknown;
    };
    if text.chars().count() > 524_288 {
        return Wifi::Unknown;
    }
    let mut connected = false;
    let mut disconnected = false;
    let mut ssid = None;
    for raw in text.split(['\r', '\n']) {
        if raw.chars().count() > 16_384 {
            return Wifi::Unknown;
        }
        let line = raw.trim();
        if matches!(line, "Wifi is not connected" | "Wifi is disabled") {
            disconnected = true;
        }
        let Some(value) = line.strip_prefix("Wifi is connected to ") else {
            continue;
        };
        let name = match value {
            "<unknown ssid>" | "<redacted>" => String::new(),
            _ => match quoted_name(value) {
                Some(name) => name,
                None => continue,
            },
        };
        // Не показываем неоднозначное имя и управляющие символы, включая смену направления текста.
        ssid = (!connected
            && name.chars().count() <= 64
            && name.chars().all(|c| {
                c == ' ' || c.escape_debug().next() != Some('\\') || matches!(c, '\\' | '"' | '\'')
            })
            && !matches!(
                name.trim().to_ascii_lowercase().as_str(),
                "" | "<unknown ssid>" | "<redacted>" | "redacted" | "<unknown>" | "unknown ssid"
            ))
        .then_some(name);
        connected = true;
    }
    match (connected, disconnected) {
        (true, false) => Wifi::Connected(ssid),
        (false, true) => Wifi::Disconnected,
        _ => Wifi::Unknown,
    }
}

fn read_wifi(data: Result<Vec<u8>>) -> Result<Wifi> {
    match data {
        Ok(raw) => Ok(wifi_status(&Zeroizing::new(raw))),
        Err("PROBE_FAILED" | "TIMEOUT") => Ok(Wifi::Unknown),
        Err(e) => Err(e),
    }
}

pub fn inspect(
    path: &Path,
    s: &str,
    online: bool,
    mut read: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<Report> {
    let p = load(path, s)?;
    let checked = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let raw = read("network")?;
    let vpn = vpn_active(&raw);
    let config = Zeroizing::new(read("proxy_settings")?);
    let (summary, validated) = network_status(&raw, None).ok_or("Нет данных Android о сети")?;
    let wifi = read_wifi(read("wifi_status"))?;
    let mut report = Report {
        mode: p.mode.clone(),
        expected_country: p.country.clone(),
        vpn_active: vpn,
        wifi_connected: match &wifi {
            Wifi::Connected(_) => Some(true),
            Wifi::Disconnected => Some(false),
            Wifi::Unknown => None,
        },
        ..Report::default()
    };
    report.add("USB / ADB", Good, "Телефон отвечает");
    let level = match validated {
        Some(true) => Good,
        Some(false) => Warning,
        None => Info,
    };
    report.add("Сеть Android", level, summary.clone());
    match &wifi {
        Wifi::Connected(Some(name)) => report.add("Wi-Fi", Good, format!("Подключено к «{name}»")),
        Wifi::Connected(None) => report.add(
            "Wi-Fi",
            Info,
            "Подключено, имя сети скрыто или неоднозначно",
        ),
        Wifi::Disconnected => report.add("Wi-Fi", Info, "Нет подключения по Wi-Fi"),
        Wifi::Unknown => report.add("Wi-Fi", Info, "Android не сообщил состояние Wi-Fi"),
    }
    let recheck = |read: &mut dyn FnMut(&str) -> Result<Vec<u8>>| -> Result<()> {
        if read("proxy_settings")? != *config || read_wifi(read("wifi_status"))? != wifi {
            return Err(CHANGED);
        }
        let after = read("network")?;
        if vpn_active(&after) != vpn
            || network_status(&after, None) != Some((summary.clone(), validated))
            || network_id(&raw) != network_id(&after)
            || load(path, s)? != p
        {
            return Err(CHANGED);
        }
        Ok(())
    };
    let (observed, dns) = match proxy(&config) {
        Ok(values) => values,
        Err(e) => {
            report.add("HTTP-прокси", Warning, e);
            if online {
                report.add(
                    "Внешний IP",
                    Warning,
                    "Запрос пропущен. Маршрут не подтверждён.",
                );
            }
            recheck(&mut read)?;
            return Ok(report);
        }
    };
    let (level, mode) = match dns {
        "hostname" => (
            Warning,
            "Частный DNS задан вручную. При проблемах проверьте доступность DNS-сервера.",
        ),
        "off" => (Info, "Частный DNS отключён"),
        "opportunistic" => (Good, "Автоматический режим"),
        _ => (Info, "Режим частного DNS неизвестен"),
    };
    report.add("DNS", level, mode);
    report.review_dns = dns == "hostname";
    report.add(
        "HTTP-прокси",
        Info,
        if observed.is_some() {
            "Включён"
        } else {
            "Отключён"
        },
    );
    let owner = if matches!(p.mode.as_str(), "vless_cascade" | "direct") && vpn == Some(true) {
        match read("vpn_owner") {
            Ok(raw) => Some(raw),
            Err("PROBE_FAILED" | "TIMEOUT") => None,
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    let (level, verdict) = compare(
        &p,
        observed,
        vpn,
        owner.as_deref().and_then(|b| std::str::from_utf8(b).ok()),
    );
    let owners = vpn_owners(owner.as_deref().and_then(|b| std::str::from_utf8(b).ok()));
    report.vpn_is_v2box = vpn == Some(true) && owners.len() == 1 && owners.contains(V2BOX);
    report.observed_proxy = observed.is_some();
    report.needs_v2box_connect = p.mode == "vless_cascade" && vpn == Some(false);
    report.needs_v2box_disconnect =
        p.mode == "direct" && vpn == Some(true) && (owners.is_empty() || owners.contains(V2BOX));
    report.review_proxy = match p.mode.as_str() {
        "http_proxy" => valid_endpoint(&p.endpoint) && observed != Some(p.endpoint.as_str()),
        "direct" | "" | "vless_cascade" => observed.is_some(),
        _ => false,
    };
    report.add("Профиль", level, verdict);
    let via_proxy = observed.is_some() && p.mode == "http_proxy" && level == Good;
    if online && observed.is_some() && !via_proxy {
        report.add(
            "Внешний IP",
            Warning,
            "Запрос пропущен. Сначала уберите лишний HTTP-прокси или подтвердите привязку.",
        );
    }
    let exit = if online && (observed.is_none() || via_proxy) {
        let response = match if via_proxy {
            read(&format!("public_ip_proxy:{}", p.endpoint.as_str()))
        } else {
            read("public_ip")
        } {
            Ok(raw) => external(&raw),
            Err("TIMEOUT" | "PROBE_FAILED") => {
                Err("IP недоступен. Проверьте подключение телефона и работу VPN/прокси")
            }
            Err(e) => return Err(e),
        };
        match response {
            Ok(exit) => Some(exit),
            Err(message) => {
                report.ip_probe_failed = true;
                report.add("Внешний IP", Error, message);
                None
            }
        }
    } else {
        None
    };
    recheck(&mut read)?;
    if let Some(exit) = exit {
        if via_proxy
            || (observed.is_none()
                && match p.mode.as_str() {
                    "direct" => vpn == Some(false),
                    "vless_cascade" => vpn == Some(true) && level != Error,
                    _ => false,
                })
        {
            report.confirmed_ip = Some(exit.ip);
        }
        report.exit_cc = exit.cc.clone();
        report.exit_city = exit.city.clone();
        let (level, description) = country_result(&exit.cc, &p.country);
        report.country_mismatch = level == Error;
        let location = if exit.city.is_empty() {
            format!("{} · {} · {description}", exit.ip, exit.cc)
        } else {
            format!("{} · {} ({}) · {description}", exit.ip, exit.cc, exit.city)
        };
        report.add("Внешний IP", level, location);
        if let Err(e) = persist(path, s, &p, &exit, vpn, dns, via_proxy, &checked) {
            if e == CHANGED {
                return Err(e);
            }
            report.add("Сохранение", Warning, e);
        }
    }
    Ok(report)
}
#[cfg(test)]
mod tests {
    use super::*;
    const OFF: &[u8] = b"null\n:0\nnull\nnull\nnull\nopportunistic\n";

    #[test]
    fn wifi_names_are_bounded_and_only_come_from_connection_lines() {
        let raw = r#"Wifi is connected to "Офис \"А\" \\ 5G"
WifiInfo: SSID: "Private", BSSID: aa:bb:cc:dd:ee:ff"#;
        assert!(wifi_status(raw.as_bytes()) == Wifi::Connected(Some("Офис \"А\" \\ 5G".into())));
        for value in [
            "<unknown ssid>",
            "<redacted>",
            "\"<UNKNOWN>\"",
            "\"\"",
            "\"bad\0name\"",
            "\"bad\u{202e}name\"",
            &format!("\"{}\"", "a".repeat(65)),
        ] {
            assert!(
                wifi_status(format!("Wifi is connected to {value}").as_bytes())
                    == Wifi::Connected(None)
            );
        }
        assert!(
            wifi_status(b"Wifi is connected to \"A\"\nWifi is connected to \"B\"")
                == Wifi::Connected(None)
        );
        assert!(wifi_status(b"Wifi is disabled\r\n") == Wifi::Disconnected);
        assert!(wifi_status(b"Wifi is not connected") == Wifi::Disconnected);
        for raw in [
            "Wifi is connected to \"A\"\nWifi is disabled",
            "Wifi is connected to \"A\" BSSID: secret",
            "WifiInfo: SSID: hidden",
            &"a".repeat(16385),
        ] {
            assert!(wifi_status(raw.as_bytes()) == Wifi::Unknown);
        }
    }

    #[test]
    fn wifi_recheck_prevents_stale_ip_and_propagates_session_loss() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        for (next, expected) in [
            (Ok(b"Wifi is connected to \"B\"".to_vec()), CHANGED),
            (Err("USB_SESSION_CHANGED"), "USB_SESSION_CHANGED"),
        ] {
            let mut first = true;
            let result = inspect(&path, "A", true, |key| match key {
                "network" => Ok(NET.into()),
                "proxy_settings" => Ok(OFF.into()),
                "public_ip" => Ok(GEO.into()),
                "wifi_status" if first => {
                    first = false;
                    Ok(b"Wifi is connected to \"A\"".to_vec())
                }
                "wifi_status" => next.clone(),
                _ => panic!(),
            });
            assert_eq!(result, Err(expected));
            assert!(!path.exists());
        }
    }

    #[test]
    fn local_wifi_report_excludes_unrelated_android_details() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("network");
        let report = inspect(&path, "A", false, |step| match step {
            "network" => Ok(NET.into()),
            "proxy_settings" => Ok(OFF.into()),
            "wifi_status" => {
                Ok(b"Wifi is connected to \"Office\"\nWifiInfo: BSSID: PRIVATE".to_vec())
            }
            _ => panic!(),
        })
        .unwrap();
        assert!(report.contains("Office") && !report.contains("PRIVATE"));
        assert!(!path.exists());
    }
    const NET: &[u8] = b"default via 10.1.1.1 dev wlan0";
    const GEO: &[u8] = br#"{"ip":"203.0.113.8","country":"de","unknown":"private"}"#;
    #[test]
    fn rejects_partial_settings_and_unsafe_addresses() {
        for value in [
            "user@host:80",
            "host:80;id",
            "a:1:2",
            "1.2.3.400:80",
            "a:65536",
            "host:0",
            "a:01",
            "a-.b:80",
        ] {
            assert!(!valid_endpoint(value))
        }
        assert!(valid_endpoint("a.example:8080"));
        assert!(valid_endpoint("127.0.0.1:8080"));
        assert_eq!(proxy(OFF), Ok((None, "opportunistic")));
        for v in [
            "null\n:0",
            "pac\n:0\nnull\nnull\nnull",
            "null\na:1\nb\n1\nnull",
            "null\na:1\na\n1\nexclude",
        ] {
            assert!(proxy(format!("{v}\noff").as_bytes()).is_err())
        }
    }
    #[test]
    fn local_does_not_contact_services_or_create_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let text = inspect(&path, "a", false, |step| match step {
            "network" => Ok(NET.into()),
            "wifi_status" => Err("PROBE_FAILED"),
            "proxy_settings" => Ok(OFF.into()),
            _ => panic!(),
        })
        .unwrap();
        assert!(text.contains("Привязки нет"));
        assert!(!path.exists());
    }
    #[test]
    fn compares_active_profile_without_disclosing_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE phone_bindings(serial,mode,endpoint,expected_country,updated_at,cascade_id);INSERT INTO phone_bindings VALUES('a','http_proxy','','','old','');CREATE TABLE cascade_profiles(id,updated_at,expected_country,entry_host,entry_port,is_active);INSERT INTO cascade_profiles VALUES('c','v1','NL','private.local',3128,1)").unwrap();
        let p = load(&path, "a").unwrap();
        assert_eq!(p.country, "NL");
        let text = inspect(&path, "a", true, |step| match step {
            "network" => Ok(NET.into()),
            "wifi_status" => Err("PROBE_FAILED"),
            "proxy_settings" => {
                Ok(b"null\nprivate.local:3128\nprivate.local\n3128\nnull\noff".to_vec())
            }
            "public_ip_proxy:private.local:3128" => Ok(GEO.into()),
            _ => panic!(),
        })
        .unwrap();
        assert_eq!(text.confirmed_ip, Some(external(GEO).unwrap().ip));
        assert!(!text.review_proxy);
        let method: String = db
            .query_row(
                "SELECT probe_method FROM phone_exit_states WHERE serial='a'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(method, "native_proxy_https:country-is");
        assert!(text.contains("совпадает") && !text.contains("private.local"));
        db.execute("UPDATE cascade_profiles SET updated_at='v2'", [])
            .unwrap();
        assert_eq!(
            persist(
                &path,
                "a",
                &p,
                &external(GEO).unwrap(),
                None,
                "",
                false,
                "2026"
            ),
            Err(CHANGED)
        );
    }
    #[test]
    fn exit_saved_only_after_recheck() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let mut reads = 0;
        let result = inspect(&path, "A", true, |step| match step {
            "network" => Ok(NET.into()),
            "wifi_status" => Err("PROBE_FAILED"),
            "proxy_settings" => {
                reads += 1;
                if reads > 1 {
                    Ok(vec![])
                } else {
                    Ok(OFF.into())
                }
            }
            "public_ip" => Ok(GEO.into()),
            _ => panic!(),
        });
        assert_eq!(result, Err(CHANGED));
        assert!(!path.exists());
        let report = inspect(&path, "A", true, |step| match step {
            "network" => Ok(NET.into()),
            "wifi_status" => Err("PROBE_FAILED"),
            "proxy_settings" => Ok(OFF.into()),
            "public_ip" => Ok(GEO.into()),
            _ => panic!(),
        })
        .unwrap();
        assert!(report.contains("203.0.113.8") && !report.contains("private"));
        let db = Connection::open(&path).unwrap();
        let cc: String = db
            .query_row(
                "SELECT country_code FROM phone_exit_states WHERE serial='A'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cc, "DE");
        assert_eq!(
            db.query_row(
                "SELECT private_dns_mode FROM phone_exit_states",
                [],
                |row| row.get::<_, String>(0)
            )
            .unwrap(),
            "opportunistic"
        );
        assert!(persist(
            &path,
            "A",
            &Profile::default(),
            &external(GEO).unwrap(),
            None,
            "",
            false,
            "2001"
        )
        .is_err());
    }
    #[test]
    fn validates_location_and_rules() {
        for v in [
            "{}",
            r#"{"ip":"invalid","country":"DE"}"#,
            r#"{"ip":"127.0.0.1","country":"DE"}"#,
            r#"{"ip":"203.0.113.9","country":"BAD"}"#,
        ] {
            assert!(external(v.as_bytes()).is_err())
        }
        assert_eq!(country("DE", "NL, de"), "Страна совпадает");
        assert_eq!(country("DE", "!DE"), "Страна не совпадает");
    }

    #[test]
    fn change_of_default_network_does_not_replace_previous_exit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        persist(
            &path,
            "a",
            &Profile::default(),
            &external(GEO).unwrap(),
            None,
            "",
            false,
            "2020-01-01",
        )
        .unwrap();
        let mut id = 0;
        let result = inspect(&path, "a", true, |key| match key {
            "network" => {
                id += 1;
                Ok(format!("Active default network: {id}\nCurrent Networks:\n  NetworkAgentInfo{{network{{{id}}} nc{{Transports: WIFI}}}}\nStatus:\n").into_bytes())
            }
            "wifi_status" => Err("PROBE_FAILED"),
            "proxy_settings" => Ok(OFF.into()),
            "public_ip" => Ok(br#"{"ip":"203.0.113.11","country":"FR"}"#.into()),
            _ => panic!(),
        });
        assert_eq!(result, Err(CHANGED));
        let db = Connection::open(path).unwrap();
        assert_eq!(
            db.query_row("SELECT country_code FROM phone_exit_states", [], |r| r
                .get::<_, String>(
                0
            ))
            .unwrap(),
            "DE"
        );
    }

    #[test]
    fn unavailable_service_keeps_local_report_but_disconnect_aborts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        for error in [
            "TIMEOUT",
            "PROBE_FAILED",
            "USB_DISCONNECTED",
            "USB_SESSION_CHANGED",
            "Проверка остановлена",
        ] {
            let result = inspect(&path, "a", true, |key| match key {
                "network" => Ok(NET.into()),
                "wifi_status" => Err("PROBE_FAILED"),
                "proxy_settings" => Ok(OFF.into()),
                "public_ip" => Err(error),
                _ => panic!(),
            });
            if matches!(error, "TIMEOUT" | "PROBE_FAILED") {
                let report = result.unwrap();
                assert!(report.contains("Привязки нет") && report.contains("IP недоступен"));
            } else {
                assert_eq!(result, Err(error));
            }
            assert!(!path.exists());
        }
    }

    #[test]
    fn refuses_writes_to_future_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA user_version=9").unwrap();
        assert!(persist(
            &path,
            "a",
            &Profile::default(),
            &external(GEO).unwrap(),
            None,
            "",
            false,
            "2020-01-01"
        )
        .is_err());
        assert!(!db.table_exists(None, "phone_exit_states").unwrap());
    }
    #[test]
    fn offline_report_warns_without_contacting_external_service() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db");
        let report = inspect(&db, "A", false, |step| match step {
            "network" => Ok(b"Active default network: none\nCurrent Networks:\nStatus:\n".to_vec()),
            "wifi_status" => Err("PROBE_FAILED"),
            "proxy_settings" => Ok(OFF.into()),
            _ => panic!(),
        })
        .unwrap();
        assert_eq!(report.level(), Warning);
        assert!(report
            .steps
            .iter()
            .any(|s| s.title == "Сеть Android" && s.level == Warning));
        assert!(!db.exists());
    }
    #[test]
    fn local_diagnostics_discard_network_changes_even_when_proxy_is_ambiguous() {
        let dir = tempfile::tempdir().unwrap();
        for proxy in [OFF, b"bad".as_slice()] {
            let mut n = 0;
            let result = inspect(&dir.path().join("db"), "A", false, |step| match step {
                "network" => {
                    n += 1;
                    Ok(format!("Active default network: {n}\nCurrent Networks:\n  NetworkAgentInfo{{network{{{n}}} nc{{Transports: WIFI}}}}\nStatus:\n").into_bytes())
                }
                "wifi_status" => Err("PROBE_FAILED"),
                "proxy_settings" => Ok(proxy.into()),
                _ => panic!(),
            });
            assert_eq!(result, Err(CHANGED));
        }
    }
    #[test]
    fn route_report_distinguishes_errors_warnings_and_information() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        Connection::open(&path).unwrap().execute_batch("CREATE TABLE phone_bindings(serial,mode,endpoint,expected_country,updated_at,cascade_id);INSERT INTO phone_bindings VALUES('A','http_proxy','private.local:80','NL','old','')").unwrap();
        let report = inspect(&path, "A", true, |key| match key {
            "network" => Ok(NET.into()),
            "wifi_status" => Err("PROBE_FAILED"),
            "proxy_settings" => Ok(b"null\nother.local:80\nnull\nnull\nnull\nhostname\n".to_vec()),
            _ => panic!(),
        })
        .unwrap();
        assert_eq!(report.level(), Error);
        for (title, level) in [
            ("USB / ADB", Good),
            ("DNS", Warning),
            ("HTTP-прокси", Info),
            ("Профиль", Error),
            ("Внешний IP", Warning),
        ] {
            assert!(report
                .steps
                .iter()
                .any(|step| step.title == title && step.level == level));
        }
        assert!(report.review_proxy);
        assert!(report.review_dns);
        assert!(!report.contains(".local"));
        assert_eq!(country_result("DE", "NL").0, Error);
        assert_eq!(country_result("DE", "").0, Info);
        assert_eq!(country_result("DE", "DE").0, Good);
    }

    #[test]
    fn external_parses_http_wrapped_ip_api_and_v2box_is_ok_when_verified() {
        let http_reply = b"/system/bin/sh: curl: inaccessible or not found\nHTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"status\":\"success\",\"country\":\"Germany\",\"countryCode\":\"DE\",\"city\":\"Frankfurt am Main\",\"isp\":\"1&1 Versatel GmbH\",\"query\":\"23.27.67.164\"}";
        let exit = external(http_reply).unwrap();
        assert_eq!(exit.ip.to_string(), "23.27.67.164");
        assert_eq!(exit.cc, "DE");
        assert_eq!(exit.city, "Frankfurt am Main");
        assert_eq!(exit.source, "ip-api");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE phone_bindings(serial,mode,endpoint,expected_country,updated_at,cascade_id);INSERT INTO phone_bindings VALUES('A','vless_cascade','','DE','old','')")
            .unwrap();
        let vpn_net = b"Active default network: 105\nCurrent Networks:\n  NetworkAgentInfo{network{105} nc{Transports: WIFI|VPN Capabilities: INTERNET&VALIDATED}}\nStatus:\n";
        let report = inspect(&path, "A", true, |key| match key {
            "network" => Ok(vpn_net.to_vec()),
            "wifi_status" => Ok(b"Wifi is connected to \"LabWiFi\"".to_vec()),
            "proxy_settings" => Ok(OFF.into()),
            "vpn_owner" => Ok(b"10169:dev.hexasoftware.v2box\n".to_vec()),
            "public_ip" => Ok(http_reply.to_vec()),
            _ => panic!("unexpected step {key}"),
        })
        .unwrap();
        assert!(report.level() <= Info);
        assert!(report.vpn_is_v2box);
        assert_eq!(report.confirmed_ip.unwrap().to_string(), "23.27.67.164");
        assert!(!report.country_mismatch);
        assert!(!report.can_auto_repair());
    }
}
