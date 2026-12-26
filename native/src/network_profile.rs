//! Read only the fields needed to compare Android settings with the local profile.
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{path::Path, time::Duration};
use zeroize::Zeroizing;
pub const DB: &str = "Не удалось проверить настройки сети";
pub const V2BOX: &str = "dev.hexasoftware.v2box";
#[derive(Default, PartialEq, Eq)]
pub struct Profile {
    pub mode: String,
    pub endpoint: Zeroizing<String>,
    pub country: String,
    binding_stamp: String,
    cascade: Option<(String, String)>,
}
pub fn profile(db: &Connection, s: &str) -> rusqlite::Result<Profile> {
    if !db.table_exists(None, "phone_bindings")? {
        return Ok(Profile::default());
    }
    let binding = db
        .query_row(
            "SELECT mode, CASE WHEN mode='http_proxy' THEN endpoint ELSE '' END,
                expected_country,updated_at,cascade_id
         FROM phone_bindings WHERE serial=?",
            [s],
            |r| {
                let profile = Profile {
                    mode: r.get(0)?,
                    endpoint: Zeroizing::new(r.get(1)?),
                    country: r.get(2)?,
                    binding_stamp: r.get(3)?,
                    cascade: None,
                };
                Ok((profile, r.get::<_, String>(4)?))
            },
        )
        .optional()?;
    let Some((mut p, id)) = binding else {
        return Ok(Profile::default());
    };
    if p.mode != "direct" && db.table_exists(None, "cascade_profiles")? {
        let mut stmt=db.prepare("SELECT id,updated_at,expected_country,entry_host,entry_port FROM cascade_profiles WHERE (?1='' AND is_active=1) OR (?1<>'' AND id=?1) LIMIT 2")?;
        let mut rows = stmt.query([&id])?;
        if let Some(row) = rows.next()? {
            p.cascade = Some((row.get(0)?, row.get(1)?));
            if p.country.is_empty() {
                p.country = row.get(2)?
            }
            if p.mode == "http_proxy" && p.endpoint.is_empty() {
                *p.endpoint = format!("{}:{}", row.get::<_, String>(3)?, row.get::<_, i64>(4)?)
            }
            if rows.next()?.is_some() {
                return Err(rusqlite::Error::InvalidQuery);
            }
        }
    }
    Ok(p)
}
pub fn load(path: &Path, s: &str) -> Result<Profile, &'static str> {
    if !path.try_exists().map_err(|_| DB)? {
        return Ok(Profile::default());
    }
    let mut db =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|_| DB)?;
    db.busy_timeout(Duration::from_millis(250))
        .map_err(|_| DB)?;
    let tx = db.transaction().map_err(|_| DB)?;
    let version: i64 = tx
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|_| DB)?;
    if !matches!(version, 0 | 1) {
        return Err(DB);
    }
    profile(&tx, s).map_err(|_| DB)
}
pub fn valid_endpoint(value: &str) -> bool {
    let Some((host, port)) = value.rsplit_once(':') else {
        return false;
    };
    if host.is_empty()
        || host.len() > 253
        || port.starts_with('0')
        || !port.bytes().all(|c| c.is_ascii_digit())
        || port.parse::<u16>().is_err()
    {
        return false;
    }
    if host.bytes().all(|c| c.is_ascii_digit() || c == b'.') {
        return host.parse::<std::net::Ipv4Addr>().is_ok();
    }
    !host
        .rsplit('.')
        .next()
        .unwrap()
        .bytes()
        .all(|c| c.is_ascii_digit())
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

use serde_json::Value;
use std::net::IpAddr;
const UNKNOWN: &str = "Конфигурация прокси Android не подтверждена";
pub fn proxy(raw: &[u8]) -> Result<(Option<&str>, &str), &'static str> {
    let values = std::str::from_utf8(raw)
        .map_err(|_| UNKNOWN)?
        .lines()
        .collect::<Vec<_>>();
    let [pac, current, host, port, exclude, dns] = values.as_slice() else {
        return Err(UNKNOWN);
    };
    let mode = match *dns {
        "opportunistic" | "off" | "hostname" => *dns,
        _ => "",
    };
    let unset = |v: &str| matches!(v, "" | "null");
    if !unset(pac) {
        return Err("В Android настроен PAC. Проверка маршрута недоступна");
    }
    if !unset(exclude) {
        return Err(UNKNOWN);
    }
    if unset(host) && !unset(port) && *port != "0" {
        return Err(UNKNOWN);
    }
    if !unset(host) && format!("{host}:{port}") != *current {
        return Err(UNKNOWN);
    }
    if unset(current) || *current == ":0" {
        return Ok((None, mode));
    }
    if valid_endpoint(current) {
        Ok((Some(current), mode))
    } else {
        Err(UNKNOWN)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    pub ip: IpAddr,
    pub cc: String,
    pub country_name: String,
    pub city: String,
    pub isp: String,
    pub source: &'static str,
}

fn clean_meta(value: Option<&str>) -> String {
    let raw = value.unwrap_or("").trim();
    if raw.chars().count() > 80 || raw.chars().any(char::is_control) {
        String::new()
    } else {
        raw.to_owned()
    }
}

fn json_body(bytes: &[u8]) -> &[u8] {
    if let Some(http_pos) = bytes.windows(5).position(|w| w == b"HTTP/") {
        let rest = &bytes[http_pos..];
        if let Some(pos) = rest.windows(4).position(|w| w == b"\r\n\r\n") {
            return &rest[pos + 4..];
        }
        if let Some(pos) = rest.windows(2).position(|w| w == b"\n\n") {
            return &rest[pos + 2..];
        }
    }
    if let (Some(start), Some(end)) = (
        bytes.iter().position(|&b| b == b'{'),
        bytes.iter().rposition(|&b| b == b'}'),
    ) {
        if start < end {
            return &bytes[start..=end];
        }
    }
    bytes
}

pub fn external(bytes: &[u8]) -> Result<Exit, &'static str> {
    let bad = "Не удалось подтвердить внешний IP и страну с телефона";
    if bytes.len() > 16384 {
        return Err(bad);
    }
    let body = json_body(bytes);
    let data: Value = serde_json::from_slice(body).map_err(|_| bad)?;
    let (ip_str, cc_str, country_name, city, isp, source) =
        if let (Some(ip), Some(cc)) = (data["ip"].as_str(), data["country"].as_str()) {
            (
                ip,
                cc,
                String::new(),
                clean_meta(data["city"].as_str()),
                clean_meta(data["org"].as_str()),
                "country-is",
            )
        } else if data["status"].as_str() == Some("success") {
            let ip = data["query"].as_str().ok_or(bad)?;
            let cc = data["countryCode"].as_str().ok_or(bad)?;
            (
                ip,
                cc,
                clean_meta(data["country"].as_str()),
                clean_meta(data["city"].as_str()),
                clean_meta(data["isp"].as_str()),
                "ip-api",
            )
        } else {
            return Err(bad);
        };
    let ip: IpAddr = ip_str.trim().parse().map_err(|_| bad)?;
    let cc = cc_str.trim().to_ascii_uppercase();
    if cc.len() != 2
        || !cc.bytes().all(|b| b.is_ascii_uppercase())
        || ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
    {
        return Err(bad);
    }
    Ok(Exit {
        ip,
        cc,
        country_name,
        city,
        isp,
        source,
    })
}
pub fn network_id(raw: &[u8]) -> Option<&str> {
    std::str::from_utf8(raw)
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("Active default network:").map(str::trim))
}

pub fn vpn_owners(owner: Option<&str>) -> std::collections::BTreeSet<&str> {
    owner
        .unwrap_or("")
        .lines()
        .filter_map(|line| {
            let (uid, package) = line.split_once(':')?;
            (!uid.trim().is_empty() && uid.trim().bytes().all(|c| c.is_ascii_digit()))
                .then_some(package.trim())
        })
        .collect::<std::collections::BTreeSet<_>>()
}
