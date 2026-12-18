//! Local schedule parser and calendar for unattended diagnostics.
//!
//! Isolated port of `desktop/autonomy_config.py` for `readiness`,
//! `usb_diagnostics`, `full_diagnostics` with `check_control=false`, and
//! `package_check` only. Warmup, accounts, geo, proxies and screen control are excluded.
//! The optional Hub and Telegram flags are parsed offline.

use chrono::{DateTime, NaiveDate, Timelike, Utc};
use chrono_tz::Tz;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::sync::OnceLock;

const MAX_CONFIG_BYTES: usize = 65536;
const MAX_JOBS: usize = 80;
const MIN_EVERY_SECONDS: u64 = 60;
const MAX_EVERY_SECONDS: u64 = 604800;
const SCENARIOS: &str = include_str!("../scenarios.json");
const ALLOWED: [&str; 4] = [
    "readiness",
    "usb_diagnostics",
    "full_diagnostics",
    "package_check",
];

#[derive(Clone, Debug)]
pub struct Config {
    pub check_hub: bool,
    pub telegram: bool,
    pub health: crate::watchdog::Config,
    pub zone: Tz,
    pub jobs: Vec<Job>,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub serial: String,
    pub scenario: String,
    pub version: String,
    pub params: Value,
    pub retries: u8,
    pub requires_network: bool,
    every_seconds: Option<u64>,
    at: Vec<u32>,
    window: Option<(u32, u32)>,
    start_date: Option<NaiveDate>,
    end_date: Option<NaiveDate>,
}

/// Parse 1..=80 unique local schedules, rejecting unknown fields and
/// unsupported scenarios with static Russian errors.
pub fn parse(raw: &[u8]) -> Result<Config, &'static str> {
    let config = parse_autonomy(raw)?;
    if config.jobs.is_empty() {
        return Err("Укажите от 1 до 80 уникальных расписаний.");
    }
    Ok(config)
}

/// Legacy autonomy.json also permits a watchdog without scheduled jobs.
pub fn parse_autonomy(raw: &[u8]) -> Result<Config, &'static str> {
    if raw.len() > MAX_CONFIG_BYTES {
        return Err("Конфигурация слишком большая.");
    }
    let data: Value =
        serde_json::from_slice(raw).map_err(|_| "Конфигурация должна быть JSON-объектом.")?;
    let root = data
        .as_object()
        .ok_or("Конфигурация должна содержать JSON-объект.")?;
    if root.keys().any(|key| {
        !matches!(
            key.as_str(),
            "schedules" | "watchdog" | "timezone" | "poll_seconds"
        )
    }) {
        return Err("Неизвестное поле конфигурации.");
    }
    let rows = match root.get("schedules") {
        None => &[][..],
        Some(Value::Array(rows)) if rows.len() <= MAX_JOBS => rows.as_slice(),
        _ => return Err("Укажите список не более чем из 80 расписаний."),
    };
    let mut jobs = Vec::with_capacity(rows.len());
    let mut ids = BTreeSet::new();
    for row in rows {
        let job = Job::parse(row)?;
        if !ids.insert(job.id.clone()) {
            return Err("Проверьте уникальность расписаний.");
        }
        jobs.push(job);
    }
    let health = health(root, &jobs)?;
    let zone = match root.get("timezone") {
        None => Tz::UTC,
        Some(value) => value
            .as_str()
            .and_then(|text| text.parse::<Tz>().ok())
            .ok_or("Укажите часовой пояс IANA.")?,
    };
    Ok(Config {
        health,
        zone,
        jobs,
        check_hub: root.get("watchdog").is_some_and(|v| v["check_hub"] == true),
        telegram: root.get("watchdog").is_some_and(|v| v["telegram"] == true),
    })
}

/// Merge schedule serials into Watchdog devices, drop `schedules`, and let
/// `crate::watchdog::parse` validate the remaining health settings.
fn health(
    root: &Map<String, Value>,
    jobs: &[Job],
) -> Result<crate::watchdog::Config, &'static str> {
    let mut clean = root.clone();
    clean.remove("schedules");
    if let Some(monitor) = clean.get_mut("watchdog").and_then(Value::as_object_mut) {
        for key in ["check_hub", "telegram"] {
            if monitor.remove(key).is_some_and(|v| !v.is_boolean()) {
                return Err("Параметры Hub и Telegram должны быть логическими.");
            }
        }
    }
    let mut devices = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(monitor) = clean.get("watchdog") {
        let monitor = monitor
            .as_object()
            .ok_or("Блок watchdog должен быть JSON-объектом.")?;
        match monitor.get("devices") {
            None => {}
            Some(Value::Array(items)) => {
                for item in items {
                    let serial = item.as_str().ok_or("Некорректный serial в Watchdog.")?;
                    if seen.insert(serial.to_owned()) {
                        devices.push(serial.to_owned());
                    }
                }
            }
            Some(_) => return Err("Некорректный serial в Watchdog."),
        }
    }
    for job in jobs {
        if seen.insert(job.serial.clone()) {
            devices.push(job.serial.clone());
        }
    }
    if !clean.contains_key("watchdog") {
        clean.insert("watchdog".to_owned(), Value::Object(Map::new()));
    }
    clean
        .get_mut("watchdog")
        .and_then(Value::as_object_mut)
        .ok_or("Блок watchdog должен быть JSON-объектом.")?
        .insert("devices".to_owned(), json!(devices));
    let encoded = serde_json::to_vec(&Value::Object(clean))
        .map_err(|_| "Конфигурация должна быть JSON-объектом.")?;
    crate::watchdog::parse_devices(
        &encoded,
        root.get("watchdog").is_some_and(|v| v["check_hub"] == true),
    )
}

impl Job {
    fn parse(row: &Value) -> Result<Self, &'static str> {
        let row = row
            .as_object()
            .ok_or("Расписание должно быть JSON-объектом.")?;
        let unknown = row.keys().any(|key| {
            !matches!(
                key.as_str(),
                "id" | "serial"
                    | "scenario"
                    | "params"
                    | "every_seconds"
                    | "at"
                    | "window"
                    | "retries"
                    | "requires_network"
                    | "start_date"
                    | "end_date"
            )
        });
        if unknown {
            return Err("Неизвестное поле расписания.");
        }
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| valid_id(id))
            .ok_or("Некорректный ID расписания.")?;
        let serial = row
            .get("serial")
            .and_then(Value::as_str)
            .filter(|serial| valid_serial(serial))
            .ok_or("Некорректный serial в расписании.")?;
        let scenario = match row.get("scenario") {
            None => "readiness",
            Some(v) => v
                .as_str()
                .ok_or("Расписание поддерживает встроенные диагностические сценарии.")?,
        };
        if !ALLOWED.contains(&scenario) {
            return Err("Расписание поддерживает встроенные диагностические сценарии.");
        }
        let empty = Value::Object(Map::new());
        let (version, params) = normalize(scenario, row.get("params").unwrap_or(&empty))?;
        if scenario == "full_diagnostics" && params["check_control"] == Value::Bool(true) {
            return Err("Проверку с управлением экраном запускайте вручную.");
        }
        crate::runner::validate(&json!({
            "scenario": scenario,
            "version": version.clone(),
            "params": params.clone(),
            "bindings": {"A": "1"},
        }))
        .map_err(|_| "Проверьте параметры и версию сценария.")?;

        let every_seconds = match row.get("every_seconds") {
            None => None,
            Some(v) => Some(
                v.as_u64()
                    .filter(|s| (MIN_EVERY_SECONDS..=MAX_EVERY_SECONDS).contains(s))
                    .ok_or("Некорректное значение every_seconds.")?,
            ),
        };
        let at: Vec<u32> = match row.get("at") {
            None => Vec::new(),
            Some(Value::Array(items)) => {
                let mut minutes = BTreeSet::new();
                for item in items {
                    minutes.insert(minute(item)?);
                }
                minutes.into_iter().collect()
            }
            Some(_) => return Err("Укажите время в формате ЧЧ:ММ."),
        };
        if at.is_empty() != every_seconds.is_some() {
            return Err("Укажите либо every_seconds, либо время at.");
        }
        let window = match row.get("window") {
            None => None,
            Some(Value::Array(items)) if items.len() == 2 => {
                let (start, end) = (minute(&items[0])?, minute(&items[1])?);
                if start == end {
                    return Err("Окно должно содержать два разных времени.");
                }
                Some((start, end))
            }
            Some(Value::Array(_)) => return Err("Окно должно содержать два разных времени."),
            Some(_) => return Err("Укажите время в формате ЧЧ:ММ."),
        };
        let retries = match row.get("retries") {
            None => 2,
            Some(v) => v
                .as_u64()
                .filter(|r| *r <= 5)
                .ok_or("Некорректное значение retries.")?,
        } as u8;
        let requires_network = match row.get("requires_network") {
            None => false,
            Some(v) => v
                .as_bool()
                .ok_or("requires_network должен быть true или false.")?,
        };
        let start_date = row.get("start_date").map(date).transpose()?;
        let end_date = row.get("end_date").map(date).transpose()?;
        if start_date
            .zip(end_date)
            .is_some_and(|(start, end)| start > end)
        {
            return Err("Дата окончания предшествует дате начала.");
        }
        Ok(Self {
            id: id.to_owned(),
            serial: serial.to_owned(),
            scenario: scenario.to_owned(),
            version,
            params,
            retries,
            requires_network,
            every_seconds,
            at,
            window,
            start_date,
            end_date,
        })
    }

    /// Whether the local date and window allow this schedule at `unix`.
    pub fn active(&self, unix: i64, zone: Tz) -> bool {
        local(unix, zone).is_some_and(|now| self.open(&now))
    }

    pub fn dates(&self) -> (Option<NaiveDate>, Option<NaiveDate>) {
        (self.start_date, self.end_date)
    }

    pub fn period(&self, unix: i64, zone: Tz) -> &'static str {
        local(unix, zone).map_or("unknown", |now| self.period_at(&now))
    }

    fn open(&self, now: &DateTime<Tz>) -> bool {
        self.period_at(now) == "open"
    }

    fn period_at(&self, now: &DateTime<Tz>) -> &'static str {
        let day = now.date_naive();
        if self.start_date.is_some_and(|start| day < start) {
            return "future";
        }
        if self.end_date.is_some_and(|end| day > end) {
            return "ended";
        }
        let Some((start, end)) = self.window else {
            return "open";
        };
        let minute = now.hour() * 60 + now.minute();
        let inside = if start < end {
            (start..end).contains(&minute)
        } else {
            minute >= start || minute < end
        };
        if inside {
            "open"
        } else {
            "outside_window"
        }
    }

    /// Stable slot identifier for `unix`, or `None` outside the schedule or
    /// outside the `grace` period of every `at` time.
    pub fn slot(&self, unix: i64, zone: Tz, grace: u64) -> Option<String> {
        let now = local(unix, zone)?;
        if !self.open(&now) {
            return None;
        }
        if let Some(every) = self.every_seconds {
            return Some(format!("i{}", unix.div_euclid(every as i64)));
        }
        let second = now.hour() * 3600 + now.minute() * 60 + now.second();
        let due = self.at.iter().rev().find(|&&value| {
            let delta = i64::from(second) - i64::from(value) * 60;
            delta >= 0 && (delta as u64) < grace
        })?;
        Some(format!("{}-{}", now.date_naive(), due))
    }
}

fn local(unix: i64, zone: Tz) -> Option<DateTime<Tz>> {
    DateTime::<Utc>::from_timestamp(unix, 0).map(|utc| utc.with_timezone(&zone))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 48
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn valid_serial(serial: &str) -> bool {
    !serial.is_empty()
        && serial == serial.trim()
        && serial.chars().count() <= 128
        && serial
            .chars()
            .all(|c| !c.is_control() && (c == ' ' || !c.is_whitespace()))
}

fn minute(value: &Value) -> Result<u32, &'static str> {
    let text = value.as_str().ok_or("Укажите время в формате ЧЧ:ММ.")?;
    let bytes = text.as_bytes();
    if bytes.len() != 5
        || bytes[2] != b':'
        || !bytes[..2].iter().all(u8::is_ascii_digit)
        || !bytes[3..].iter().all(u8::is_ascii_digit)
    {
        return Err("Укажите время в формате ЧЧ:ММ.");
    }
    let hour = u32::from(bytes[0] - b'0') * 10 + u32::from(bytes[1] - b'0');
    let minute = u32::from(bytes[3] - b'0') * 10 + u32::from(bytes[4] - b'0');
    if hour > 23 || minute > 59 {
        return Err("Укажите время в формате ЧЧ:ММ.");
    }
    Ok(hour * 60 + minute)
}

fn date(value: &Value) -> Result<NaiveDate, &'static str> {
    let text = value.as_str().ok_or("Укажите дату в формате ГГГГ-ММ-ДД.")?;
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| {
        bytes
            .get(range)
            .is_some_and(|part| part.iter().all(u8::is_ascii_digit))
    };
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !digits(0..4)
        || !digits(5..7)
        || !digits(8..10)
    {
        return Err("Укажите дату в формате ГГГГ-ММ-ДД.");
    }
    let number = |range: std::ops::Range<usize>| {
        text[range]
            .parse::<u32>()
            .map_err(|_| "Укажите дату в формате ГГГГ-ММ-ДД.")
    };
    let year = number(0..4)?;
    if year == 0 {
        return Err("Укажите дату в формате ГГГГ-ММ-ДД.");
    }
    NaiveDate::from_ymd_opt(year as i32, number(5..7)?, number(8..10)?)
        .ok_or("Укажите дату в формате ГГГГ-ММ-ДД.")
}

fn definitions() -> Result<&'static Value, &'static str> {
    static CACHE: OnceLock<Result<Value, &'static str>> = OnceLock::new();
    CACHE
        .get_or_init(|| serde_json::from_str(SCENARIOS).map_err(|_| "Сценарии недоступны."))
        .as_ref()
        .map_err(|error| *error)
}

/// Normalize parameters from `scenarios.json`; unknown keys and wrong types
/// are rejected.
fn normalize(scenario: &str, supplied: &Value) -> Result<(String, Value), &'static str> {
    if !ALLOWED.contains(&scenario) {
        return Err("Расписание поддерживает встроенные диагностические сценарии.");
    }
    let supplied = supplied
        .as_object()
        .ok_or("Параметры сценария должны быть JSON-объектом.")?;
    let definitions = definitions()?;
    let list = definitions["scenarios"]
        .as_array()
        .ok_or("Сценарии недоступны.")?;
    let definition = list
        .iter()
        .find(|item| item["id"].as_str() == Some(scenario))
        .ok_or("Сценарии недоступны.")?;
    let version = definition["version"]
        .as_str()
        .ok_or("Сценарии недоступны.")?
        .to_owned();
    let fields = definition["parameters"]
        .as_object()
        .ok_or("Сценарии недоступны.")?;
    if supplied.keys().any(|key| !fields.contains_key(key)) {
        return Err("Неизвестный параметр сценария.");
    }
    let mut params = Map::new();
    for (name, field) in fields {
        let value = supplied.get(name).unwrap_or(&field["default"]);
        let normalized = match field["type"].as_str().ok_or("Сценарии недоступны.")?
        {
            "int" => {
                let number = value
                    .as_i64()
                    .ok_or("Некорректное значение параметра сценария.")?;
                let low = field.get("minimum").and_then(Value::as_i64);
                let high = field.get("maximum").and_then(Value::as_i64);
                if low.is_some_and(|low| number < low) || high.is_some_and(|high| number > high) {
                    return Err("Некорректное значение параметра сценария.");
                }
                Value::from(number)
            }
            "bool" => Value::Bool(
                value
                    .as_bool()
                    .ok_or("Некорректное значение параметра сценария.")?,
            ),
            "str" => {
                let text = value
                    .as_str()
                    .ok_or("Некорректное значение параметра сценария.")?;
                if let Some(choices) = field.get("choices").and_then(Value::as_array) {
                    if !choices.iter().any(|choice| choice.as_str() == Some(text)) {
                        return Err("Некорректное значение параметра сценария.");
                    }
                }
                Value::String(text.to_owned())
            }
            _ => return Err("Сценарии недоступны."),
        };
        params.insert(name.clone(), normalized);
    }
    Ok((version, Value::Object(params)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(text)
            .unwrap()
            .timestamp()
    }

    fn job(raw: &str) -> Job {
        Job::parse(&serde_json::from_str(raw).unwrap()).unwrap()
    }

    #[test]
    fn parses_config_and_normalizes_params() {
        let config = parse(
            br#"{
                "timezone": "Europe/Samara", "poll_seconds": 45,
                "watchdog": {"devices": ["A", "B"], "min_battery": 10, "max_temperature": 50},
                "schedules": [
                    {"id": "one", "serial": "B", "params": {"min_battery": 30}, "every_seconds": 60},
                    {"id": "two", "serial": "C", "scenario": "full_diagnostics",
                     "at": ["08:00"], "window": ["23:00", "01:00"], "retries": 1,
                     "requires_network": true, "start_date": "2026-01-01", "end_date": "2026-12-31"}
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(
            config.health.devices,
            vec!["A".to_owned(), "B".to_owned(), "C".to_owned()]
        );
        assert_eq!(config.health.poll_seconds, 45);
        assert_eq!(config.zone, "Europe/Samara".parse::<Tz>().unwrap());
        assert_eq!(config.jobs.len(), 2);
        assert_eq!(config.jobs[0].scenario, "readiness");
        assert_eq!(config.jobs[0].version, "1.0.0");
        assert_eq!(config.jobs[0].params, json!({"min_battery": 30}));
        assert_eq!(config.jobs[1].version, "1.1.0");
        assert_eq!(
            config.jobs[1].params,
            json!({"min_battery": 20, "check_control": false})
        );

        let usb = job(r#"{"id":"u","serial":"A","scenario":"usb_diagnostics","every_seconds":60}"#);
        assert_eq!(usb.params, json!({"check_frame": false}));
        let package =
            job(r#"{"id":"p","serial":"A","scenario":"package_check","every_seconds":60}"#);
        assert_eq!(package.version, "1.0.0");
        assert_eq!(package.params, json!({"package": "com.android.settings"}));
    }

    #[test]
    fn window_crosses_midnight_and_grace_bounds() {
        let zone = Tz::UTC;
        let job =
            job(r#"{"id":"b","serial":"A","at":["00:05","00:06"],"window":["23:00","01:00"]}"#);
        assert!(!job.active(at("2026-12-07T22:59:59Z"), zone));
        assert!(job.active(at("2026-12-07T23:00:00Z"), zone));
        assert!(job.active(at("2026-12-08T00:59:59Z"), zone));
        assert!(!job.active(at("2026-12-08T01:00:00Z"), zone));
        assert_eq!(job.slot(at("2026-12-08T00:04:59Z"), zone, 180), None);
        assert_eq!(
            job.slot(at("2026-12-08T00:05:00Z"), zone, 180).as_deref(),
            Some("2026-12-08-5")
        );
        assert_eq!(
            job.slot(at("2026-12-08T00:08:59Z"), zone, 180).as_deref(),
            Some("2026-12-08-6")
        );
        assert_eq!(job.slot(at("2026-12-08T00:09:00Z"), zone, 180), None);
    }

    #[test]
    fn every_seconds_uses_floor_division() {
        let zone = Tz::UTC;
        let job = job(r#"{"id":"e","serial":"A","every_seconds":60}"#);
        assert_eq!(job.slot(119, zone, 0).as_deref(), Some("i1"));
        assert_eq!(job.slot(120, zone, 0).as_deref(), Some("i2"));
        assert_eq!(job.slot(-1, zone, 0).as_deref(), Some("i-1"));
        assert!(job.active(-1, zone));
    }

    #[test]
    fn date_and_dst_follow_zone_calendar() {
        let kiritimati: Tz = "Pacific/Kiritimati".parse().unwrap();
        let dated = job(r#"{"id":"d","serial":"A","every_seconds":60,
                "start_date":"2026-12-08","end_date":"2026-12-08"}"#);
        assert_eq!(
            dated.period(at("2026-12-07T09:59:00Z"), kiritimati),
            "future"
        );
        assert_eq!(dated.period(at("2026-12-07T10:00:00Z"), kiritimati), "open");
        assert_eq!(
            dated.period(at("2026-12-08T10:00:00Z"), kiritimati),
            "ended"
        );
        assert!(!dated.active(at("2026-12-07T09:59:00Z"), kiritimati));
        assert!(dated.active(at("2026-12-07T10:00:00Z"), kiritimati));
        assert!(dated.active(at("2026-12-08T09:59:00Z"), kiritimati));
        assert!(!dated.active(at("2026-12-08T10:00:00Z"), kiritimati));

        let zone: Tz = "America/New_York".parse().unwrap();
        let fall = job(r#"{"id":"fall","serial":"A","at":["01:30"]}"#);
        assert_eq!(
            fall.slot(at("2026-11-01T05:30:00Z"), zone, 180).as_deref(),
            Some("2026-11-01-90")
        );
        assert_eq!(
            fall.slot(at("2026-11-01T06:30:00Z"), zone, 180).as_deref(),
            Some("2026-11-01-90")
        );
        let spring =
            job(r#"{"id":"spring","serial":"A","at":["03:00"],"window":["02:00","04:00"]}"#);
        assert!(!spring.active(at("2026-03-08T06:59:00Z"), zone));
        assert!(spring.active(at("2026-03-08T07:00:00Z"), zone));
        assert_eq!(
            spring.slot(at("2026-03-08T07:00:00Z"), zone, 60).as_deref(),
            Some("2026-03-08-180")
        );
    }

    #[test]
    fn rejects_invalid_configurations() {
        for raw in [
            r#"{}"#,
            r#"{"schedules":[]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60}],"extra":1}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60,"version":"1.0.0"}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60,"params":{"unknown":true}}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","scenario":"google_warmup","every_seconds":60}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","scenario":"phone_geo_setup","every_seconds":60}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","scenario":"full_diagnostics","params":{"check_control":true},"every_seconds":60}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","scenario":"readiness","params":{"min_battery":20,"check_control":false},"every_seconds":60}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60,"at":["08:00"]}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A"}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","at":[]}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":59}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":604801}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60,"window":["08:00","08:00"]}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60,"window":["08:00"]}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60,"retries":6}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60,"requires_network":"yes"}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60,"start_date":"2026-13-01"}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60,"start_date":"2026-12-08","end_date":"2026-12-07"}]}"#,
            r#"{"timezone":"Mars/Olympus","schedules":[{"id":"j","serial":"A","every_seconds":60}]}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60}],"watchdog":{"check_hub":1}}"#,
            r#"{"schedules":[{"id":"j","serial":"A","every_seconds":60}],"watchdog":{"telegram":"true"}}"#,
            r#"{"schedules":[{"id":"bad id","serial":"A","every_seconds":60}]}"#,
            r#"{"schedules":[{"id":"j","serial":"host:5555","every_seconds":60}]}"#,
        ] {
            assert!(parse(raw.as_bytes()).is_err(), "{raw}");
        }
        assert!(parse(&vec![b' '; MAX_CONFIG_BYTES + 1]).is_err());
        for raw in [&b""[..], b"[]", b"{"] {
            assert!(parse(raw).is_err());
        }
    }

    #[test]
    fn rejects_duplicates_and_limits() {
        let duplicate = r#"{"schedules":[
            {"id":"j","serial":"A","every_seconds":60},
            {"id":"j","serial":"B","every_seconds":60}
        ]}"#;
        assert!(parse(duplicate.as_bytes()).is_err());

        let jobs = |count: usize, serial: bool| {
            (0..count)
                .map(|i| {
                    let serial = if serial {
                        format!("S{i}")
                    } else {
                        "A".to_owned()
                    };
                    format!(r#"{{"id":"j{i}","serial":"{serial}","every_seconds":60}}"#)
                })
                .collect::<Vec<_>>()
                .join(",")
        };
        assert!(parse(format!(r#"{{"schedules":[{}]}}"#, jobs(81, false)).as_bytes()).is_err());
        assert!(parse(format!(r#"{{"schedules":[{}]}}"#, jobs(21, true)).as_bytes()).is_err());
    }

    #[test]
    fn errors_do_not_echo_input() {
        let error = parse(br#"{"schedules":[{"id":"SECRET ID","serial":"A","every_seconds":60}]}"#)
            .unwrap_err();
        assert!(!error.contains("SECRET"));
    }
}
