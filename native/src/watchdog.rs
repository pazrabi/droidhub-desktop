//! Local read-only health checks. Android replies, profile addresses and device
//! identifiers never enter the report. Only health values, indexes and issue
//! codes leave this module.

use crate::usb::{Device, Session};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const BATTERY_OVERHEAT: &str = "BATTERY_OVERHEAT";
pub const BATTERY_LOW: &str = "BATTERY_LOW";
pub const BATTERY_UNKNOWN: &str = "BATTERY_UNKNOWN";
pub const NETWORK_UNAVAILABLE: &str = "NETWORK_UNAVAILABLE";
pub const V2BOX_INACTIVE: &str = "V2BOX_INACTIVE";
pub const V2BOX_MISSING: &str = "V2BOX_MISSING";
pub const PROXY_MISMATCH: &str = "PROXY_MISMATCH";

pub(crate) fn network_issue(issue: &Value) -> bool {
    matches!(
        issue.as_str(),
        Some(NETWORK_UNAVAILABLE | V2BOX_MISSING | V2BOX_INACTIVE | PROXY_MISMATCH)
    )
}
pub const USB_DISCONNECTED: &str = "USB_DISCONNECTED";
pub const USB_SESSION_CHANGED: &str = "USB_SESSION_CHANGED";
pub const ADB_UNAUTHORIZED: &str = "ADB_UNAUTHORIZED";
pub const ADB_UNAVAILABLE: &str = "ADB_UNAVAILABLE";
pub const INPUT_RECONCILE: &str = "INPUT_RECONCILE";
pub const INPUT_JOURNAL_UNAVAILABLE: &str = "INPUT_JOURNAL_UNAVAILABLE";

const MAX_CONFIG_BYTES: usize = 65536;
const MAX_DEVICES: usize = 20;
const MAX_SERIAL_BYTES: usize = 128;

/// Canonical order of issue codes in the output.
const ORDER: [&str; 13] = [
    BATTERY_OVERHEAT,
    BATTERY_LOW,
    BATTERY_UNKNOWN,
    NETWORK_UNAVAILABLE,
    V2BOX_MISSING,
    V2BOX_INACTIVE,
    PROXY_MISMATCH,
    USB_DISCONNECTED,
    USB_SESSION_CHANGED,
    ADB_UNAUTHORIZED,
    ADB_UNAVAILABLE,
    INPUT_RECONCILE,
    INPUT_JOURNAL_UNAVAILABLE,
];

/// Settings accepted from the legacy `autonomy.json`.
///
/// Only the observation subset is kept; `poll_seconds` is returned for the
/// caller's own loop and is not used by [`check`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub devices: Vec<String>,
    pub poll_seconds: u64,
    pub min_battery: u8,
    pub max_temperature: u8,
}

/// Parse the legacy configuration, accepting only the read-only Watchdog part.
///
/// Accepted top-level keys are `watchdog`, `poll_seconds`, `timezone` (ignored)
/// and an empty `schedules`. Inside `watchdog` only `devices`, `min_battery`,
/// `max_temperature` and the flags `check_hub`/`telegram` are known. An active
/// flag is rejected because this port never performs Hub checks or sends
/// Telegram messages. Errors are static Russian messages without any input
/// data.
pub fn parse(raw: &[u8]) -> Result<Config, &'static str> {
    parse_devices(raw, false)
}

pub(crate) fn parse_devices(raw: &[u8], allow_empty: bool) -> Result<Config, &'static str> {
    if raw.len() > MAX_CONFIG_BYTES {
        return Err("Конфигурация слишком большая.");
    }
    let data: Value =
        serde_json::from_slice(raw).map_err(|_| "Конфигурация должна быть JSON-объектом.")?;
    let root = data
        .as_object()
        .ok_or("Конфигурация должна содержать JSON-объект.")?;
    for key in root.keys() {
        match key.as_str() {
            "watchdog" | "poll_seconds" | "timezone" | "schedules" | "check_hub" | "telegram" => {}
            _ => return Err("Неизвестное поле конфигурации."),
        }
    }
    if root.get("schedules").is_some_and(|value| {
        value
            .as_array()
            .is_none_or(|schedules| !schedules.is_empty())
    }) {
        return Err("Расписания не поддерживаются в локальном Watchdog.");
    }
    flag(
        root,
        "check_hub",
        "Проверка Hub не поддерживается в локальном Watchdog.",
        "Параметр check_hub должен быть true или false.",
    )?;
    flag(
        root,
        "telegram",
        "Уведомления Telegram не поддерживаются в локальном Watchdog.",
        "Параметр telegram должен быть true или false.",
    )?;

    let watchdog = match root.get("watchdog") {
        None => None,
        Some(value) => Some(
            value
                .as_object()
                .ok_or("Блок watchdog должен быть JSON-объектом.")?,
        ),
    };
    if let Some(monitor) = watchdog {
        for key in monitor.keys() {
            match key.as_str() {
                "devices" | "min_battery" | "max_temperature" | "check_hub" | "telegram" => {}
                _ => return Err("Неизвестное поле конфигурации."),
            }
        }
        flag(
            monitor,
            "check_hub",
            "Проверка Hub не поддерживается в локальном Watchdog.",
            "Параметр check_hub должен быть true или false.",
        )?;
        flag(
            monitor,
            "telegram",
            "Уведомления Telegram не поддерживаются в локальном Watchdog.",
            "Параметр telegram должен быть true или false.",
        )?;
    }

    let mut devices = Vec::new();
    match watchdog.and_then(|monitor| monitor.get("devices")) {
        None => {}
        Some(Value::Array(items)) => {
            for item in items {
                devices.push(
                    item.as_str()
                        .ok_or("Некорректный serial в Watchdog.")?
                        .to_owned(),
                );
            }
        }
        Some(_) => return Err("Некорректный serial в Watchdog."),
    }
    let mut seen = BTreeSet::new();
    if (!allow_empty && devices.is_empty())
        || devices.len() > MAX_DEVICES
        || devices.iter().any(|serial| {
            !crate::pilot_usb::local(serial)
                || serial.len() > MAX_SERIAL_BYTES
                || !seen.insert(serial.as_str())
        })
    {
        return Err("Укажите от 1 до 20 уникальных USB-устройств.");
    }

    let poll_seconds = bounded(
        root.get("poll_seconds"),
        30,
        5,
        120,
        "Некорректное значение poll_seconds.",
    )?;
    let min_battery = bounded(
        watchdog.and_then(|monitor| monitor.get("min_battery")),
        15,
        0,
        100,
        "Некорректное значение min_battery.",
    )?;
    let max_temperature = bounded(
        watchdog.and_then(|monitor| monitor.get("max_temperature")),
        45,
        30,
        65,
        "Некорректное значение max_temperature.",
    )?;

    Ok(Config {
        devices,
        poll_seconds,
        min_battery: min_battery as u8,
        max_temperature: max_temperature as u8,
    })
}

fn flag(
    source: &serde_json::Map<String, Value>,
    key: &str,
    unsupported: &'static str,
    invalid: &'static str,
) -> Result<(), &'static str> {
    match source.get(key) {
        None => Ok(()),
        Some(value) => match value.as_bool() {
            Some(true) => Err(unsupported),
            Some(false) => Ok(()),
            None => Err(invalid),
        },
    }
}

fn bounded(
    value: Option<&Value>,
    default: u64,
    minimum: u64,
    maximum: u64,
    message: &'static str,
) -> Result<u64, &'static str> {
    match value {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|number| (minimum..=maximum).contains(number))
            .ok_or(message),
    }
}

/// Battery and network state read for one target in this pass.
///
/// `None` values are never carried over from an earlier pass: every target
/// starts from `Reading::default()` and any transport or session error drops
/// the reading instead of reusing it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Reading {
    level: Option<u8>,
    temperature_c: Option<f64>,
    charging: Option<bool>,
    overheat: bool,
    network_checked: bool,
    internet: Option<bool>,
}

/// Pure evaluation of one fresh reading, without any I/O.
fn evaluate(config: &Config, reading: &Reading) -> Vec<&'static str> {
    let mut issues = Vec::new();
    match reading.level {
        Some(level) => {
            if reading.overheat
                || reading
                    .temperature_c
                    .is_some_and(|value| value >= f64::from(config.max_temperature))
            {
                issues.push(BATTERY_OVERHEAT);
            }
            if level < config.min_battery && reading.charging != Some(true) {
                issues.push(BATTERY_LOW);
            }
        }
        None => issues.push(BATTERY_UNKNOWN),
    }
    if reading.network_checked && reading.internet != Some(true) {
        issues.push(NETWORK_UNAVAILABLE);
    }
    issues
}

/// Read one fixed ADB service, guarded by the session before and after.
fn read_step(device: &Device<'_>, session: &Session, step: &str) -> Result<Vec<u8>, &'static str> {
    session.check()?;
    let raw = device.read(step, &Value::Null);
    session.check()?;
    raw
}

fn transport_issue(code: &'static str) -> &'static str {
    match code {
        USB_DISCONNECTED => USB_DISCONNECTED,
        USB_SESSION_CHANGED => USB_SESSION_CHANGED,
        _ => ADB_UNAVAILABLE,
    }
}

fn rank(code: &str) -> usize {
    ORDER
        .iter()
        .position(|known| *known == code)
        .unwrap_or(ORDER.len())
}

fn entry(index: usize, reading: &Reading, mut issues: Vec<&'static str>) -> Value {
    issues.sort_by_key(|code| rank(code));
    issues.dedup();
    json!({
        "index": index,
        "level": reading.level,
        "temperature_c": reading.temperature_c,
        "charging": reading.charging,
        "issues": issues,
    })
}

// A mismatch is a network condition, not a command to change device settings.
// Re-read the binding after the Android query to discard concurrent edits.
fn binding_issue(
    db: &Path,
    serial: &str,
    network: &[u8],
    mut read: impl FnMut(&str, &Value) -> Result<Vec<u8>, &'static str>,
) -> Result<Option<&'static str>, &'static str> {
    use crate::network_profile::{load, valid_endpoint, V2BOX};
    let Ok(profile) = load(db, serial) else {
        return Ok(Some(NETWORK_UNAVAILABLE));
    };
    let issue = match profile.mode.as_str() {
        "" | "direct" => return Ok(None),
        "http_proxy" => {
            if !valid_endpoint(&profile.endpoint) {
                return Ok(Some(PROXY_MISMATCH));
            }
            let raw = zeroize::Zeroizing::new(read("proxy", &Value::Null)?);
            (raw.trim_ascii() != profile.endpoint.as_bytes()).then_some(PROXY_MISMATCH)
        }
        "vless_cascade" => {
            let raw = read("installed_app", &json!({"package":V2BOX}))?;
            if !raw
                .split(|&b| b == b'\n')
                .any(|line| line.trim_ascii().strip_prefix(b"package:") == Some(V2BOX.as_bytes()))
            {
                Some(V2BOX_MISSING)
            } else {
                (crate::phone::vpn_active(network) != Some(true)).then_some(V2BOX_INACTIVE)
            }
        }
        _ => return Ok(Some(NETWORK_UNAVAILABLE)),
    };
    if load(db, serial).is_ok_and(|after| after == profile) {
        Ok(issue)
    } else {
        Ok(Some(NETWORK_UNAVAILABLE))
    }
}

// Instant can pause during system sleep. Also watch wall time and never
// wait an entire polling interval after resume or a backward clock change.
fn remaining(interval: Duration, elapsed: Duration, wall: Option<Duration>) -> Duration {
    let Some(wall) = wall else {
        return Duration::ZERO;
    };
    if elapsed.abs_diff(wall) > Duration::from_secs(2) {
        return Duration::ZERO;
    }
    interval
        .saturating_sub(elapsed.max(wall))
        .min(Duration::from_secs(1))
}
pub fn wait_for_poll(seconds: u64, cancel: &AtomicBool) {
    let start = std::time::Instant::now();
    let wall = std::time::SystemTime::now();
    while !cancel.load(Ordering::Acquire) {
        let delay = remaining(
            Duration::from_secs(seconds),
            start.elapsed(),
            wall.elapsed().ok(),
        );
        if delay.is_zero() {
            break;
        }
        std::thread::park_timeout(delay);
    }
}

/// Take one read-only snapshot of every configured device.
///
/// A single [`Session`] and a single fresh [`crate::scan`] inventory guard the
/// whole pass. The session is never reopened: once it is lost, the remaining
/// targets are reported as `USB_SESSION_CHANGED` and no further ADB request is
/// made. Battery and network codes come only from a completed read; a transport
/// failure is reported alone, without reusing or inventing values. Targets that
/// are not reached because the caller cancelled are still listed with null
/// values and no issues, and `cancelled` is `true`.
pub fn check(config: &Config, input_dir: &Path, cancelled: &AtomicBool) -> Value {
    let mut stopped = cancelled.load(Ordering::Relaxed);
    let session = if stopped || config.devices.is_empty() {
        None
    } else {
        Session::open().ok()
    };
    let mut snapshot = None;
    if !stopped && session.is_some() && !cancelled.load(Ordering::Relaxed) {
        if let Ok(rows) = crate::scan(false) {
            snapshot = Some(rows);
        }
    }
    let network_db = input_dir
        .parent()
        .unwrap_or(input_dir)
        .join("network-module.sqlite3");
    let mut session_lost = false;
    let mut devices = Vec::with_capacity(config.devices.len());

    for (position, serial) in config.devices.iter().enumerate() {
        let index = position + 1;
        let mut reading = Reading::default();
        let mut issues = Vec::new();

        if stopped || cancelled.load(Ordering::Relaxed) {
            stopped = true;
            devices.push(entry(index, &reading, issues));
            continue;
        }

        match crate::input::pending(input_dir, serial) {
            Ok(Some(_)) => issues.push(INPUT_RECONCILE),
            Ok(None) => {}
            Err(_) => issues.push(INPUT_JOURNAL_UNAVAILABLE),
        }

        if session_lost {
            issues.push(USB_SESSION_CHANGED);
            devices.push(entry(index, &reading, issues));
            continue;
        }
        let (Some(active), Some(rows)) = (session.as_ref(), snapshot.as_ref()) else {
            issues.push(ADB_UNAVAILABLE);
            devices.push(entry(index, &reading, issues));
            continue;
        };
        if active.check().is_err() {
            session_lost = true;
            issues.push(USB_SESSION_CHANGED);
            devices.push(entry(index, &reading, issues));
            continue;
        }
        if rows.iter().any(|r| {
            r["serial"] == serial.as_str() && r["status"] == "unauthorized" && r["usb"].is_string()
        }) {
            issues.push(ADB_UNAUTHORIZED);
            devices.push(entry(index, &reading, issues));
            continue;
        }
        match crate::pilot_usb::presence(rows, serial) {
            Some(true) => {}
            Some(false) => {
                issues.push(USB_DISCONNECTED);
                devices.push(entry(index, &reading, issues));
                continue;
            }
            None => {
                issues.push(USB_SESSION_CHANGED);
                devices.push(entry(index, &reading, issues));
                continue;
            }
        }
        let transport = rows
            .iter()
            .find(|row| row["serial"] == serial.as_str())
            .and_then(|row| row["transport"].as_str())
            .and_then(crate::pilot_usb::valid_transport);
        let Some(transport) = transport else {
            issues.push(USB_SESSION_CHANGED);
            devices.push(entry(index, &reading, issues));
            continue;
        };

        if cancelled.load(Ordering::Relaxed) {
            stopped = true;
            devices.push(entry(index, &reading, issues));
            continue;
        }

        let device = Device::new(serial, &transport);
        match read_step(&device, active, "battery") {
            Ok(raw) => {
                if let Some((level, temperature, charging, overheat)) =
                    crate::phone::battery_health(&raw)
                {
                    reading.level = Some(level);
                    reading.temperature_c = temperature.filter(|value| value.is_finite());
                    reading.charging = Some(charging);
                    reading.overheat = overheat;
                }
            }
            Err(code) => {
                if code == USB_SESSION_CHANGED {
                    session_lost = true;
                }
                issues.push(transport_issue(code));
                devices.push(entry(index, &reading, issues));
                continue;
            }
        }

        if cancelled.load(Ordering::Relaxed) {
            stopped = true;
            issues.extend(evaluate(config, &reading));
            devices.push(entry(index, &reading, issues));
            continue;
        }

        match read_step(&device, active, "network") {
            Ok(raw) => {
                reading.network_checked = true;
                reading.internet = crate::phone::internet_validated(&raw);
                let result = binding_issue(&network_db, serial, &raw, |step, params| {
                    if cancelled.load(Ordering::Acquire) {
                        return Err("CANCELLED");
                    }
                    active.check()?;
                    let reply = device.read(step, params);
                    active.check()?;
                    reply
                });
                session_lost = active.check().is_err() || result == Err(USB_SESSION_CHANGED);
                if session_lost || result == Err(USB_DISCONNECTED) {
                    issues.push(if session_lost {
                        USB_SESSION_CHANGED
                    } else {
                        USB_DISCONNECTED
                    });
                    devices.push(entry(index, &Reading::default(), issues));
                    continue;
                }
                match result {
                    Ok(Some(code)) => issues.push(code),
                    Ok(None) => {}
                    Err("CANCELLED") => stopped = true,
                    Err(code) => issues.push(transport_issue(code)),
                }
            }
            Err(code) => {
                if matches!(code, USB_SESSION_CHANGED | USB_DISCONNECTED) {
                    session_lost = code == USB_SESSION_CHANGED;
                    reading = Reading::default();
                    issues.push(code);
                } else {
                    // A failed connectivity query cannot clear a temperature alarm.
                    reading.network_checked = true;
                    issues.extend(evaluate(config, &reading));
                    issues.push(transport_issue(code));
                }
                devices.push(entry(index, &reading, issues));
                continue;
            }
        }

        issues.extend(evaluate(config, &reading));
        devices.push(entry(index, &reading, issues));
    }

    json!({"cancelled": stopped || cancelled.load(Ordering::Acquire), "devices": devices})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_before_start_skips_all_io() {
        let report = check(&config(15, 45), Path::new("unused"), &AtomicBool::new(true));
        assert_eq!(report["cancelled"], true);
        assert_eq!(report["devices"][0]["level"], Value::Null);
        assert_eq!(report["devices"][0]["issues"], json!([]));
    }

    fn config(min_battery: u8, max_temperature: u8) -> Config {
        Config {
            devices: vec!["A".into()],
            poll_seconds: 30,
            min_battery,
            max_temperature,
        }
    }

    fn healthy() -> Reading {
        Reading {
            level: Some(80),
            temperature_c: Some(30.0),
            charging: Some(false),
            overheat: false,
            network_checked: true,
            internet: Some(true),
        }
    }

    #[test]
    fn parse_defaults() {
        let parsed = parse(br#"{"watchdog":{"devices":["A","B"]}}"#).unwrap();
        assert_eq!(
            parsed,
            Config {
                devices: vec!["A".into(), "B".into()],
                poll_seconds: 30,
                min_battery: 15,
                max_temperature: 45,
            }
        );
    }

    #[test]
    fn parse_accepts_timezone_and_empty_schedules() {
        let parsed = parse(
            br#"{"timezone":"Europe/Samara","schedules":[],"poll_seconds":120,"watchdog":{"devices":["A"],"min_battery":0,"max_temperature":65,"check_hub":false,"telegram":false}}"#,
        )
        .unwrap();
        assert_eq!(parsed.poll_seconds, 120);
        assert_eq!(parsed.min_battery, 0);
        assert_eq!(parsed.max_temperature, 65);
        assert_eq!(
            parse(br#"{"poll_seconds":5,"watchdog":{"devices":["A"],"min_battery":100,"max_temperature":30}}"#)
                .unwrap()
                .min_battery,
            100
        );
    }

    #[test]
    fn parse_rejects_out_of_range_and_non_integer_values() {
        for raw in [
            r#"{"watchdog":{"devices":["A"],"min_battery":101}}"#,
            r#"{"watchdog":{"devices":["A"],"min_battery":-1}}"#,
            r#"{"watchdog":{"devices":["A"],"min_battery":"15"}}"#,
            r#"{"watchdog":{"devices":["A"],"min_battery":15.0}}"#,
            r#"{"watchdog":{"devices":["A"],"max_temperature":29}}"#,
            r#"{"watchdog":{"devices":["A"],"max_temperature":66}}"#,
            r#"{"poll_seconds":4,"watchdog":{"devices":["A"]}}"#,
            r#"{"poll_seconds":121,"watchdog":{"devices":["A"]}}"#,
            r#"{"poll_seconds":30.5,"watchdog":{"devices":["A"]}}"#,
        ] {
            assert!(parse(raw.as_bytes()).is_err(), "{raw}");
        }
    }

    #[test]
    fn parse_rejects_unknown_fields() {
        for raw in [
            r#"{"watchdog":{"devices":["A"]},"extra":1}"#,
            r#"{"watchdog":{"devices":["A"],"extra":1}}"#,
            r#"{"watchdog":{"devices":["A"],"timezone":"UTC"}}"#,
        ] {
            assert_eq!(
                parse(raw.as_bytes()).unwrap_err(),
                "Неизвестное поле конфигурации."
            );
        }
    }

    #[test]
    fn parse_rejects_active_automation() {
        assert_eq!(
            parse(br#"{"watchdog":{"devices":["A"],"check_hub":true}}"#).unwrap_err(),
            "Проверка Hub не поддерживается в локальном Watchdog."
        );
        assert_eq!(
            parse(br#"{"watchdog":{"devices":["A"],"telegram":true}}"#).unwrap_err(),
            "Уведомления Telegram не поддерживаются в локальном Watchdog."
        );
        assert_eq!(
            parse(br#"{"check_hub":true,"watchdog":{"devices":["A"]}}"#).unwrap_err(),
            "Проверка Hub не поддерживается в локальном Watchdog."
        );
        assert_eq!(
            parse(br#"{"watchdog":{"devices":["A"],"telegram":"yes"}}"#).unwrap_err(),
            "Параметр telegram должен быть true или false."
        );
        assert_eq!(
            parse(br#"{"schedules":[{"id":"job"}],"watchdog":{"devices":["A"]}}"#).unwrap_err(),
            "Расписания не поддерживаются в локальном Watchdog."
        );
    }

    #[test]
    fn parse_rejects_bad_devices() {
        for raw in [
            r#"{}"#,
            r#"{"watchdog":{}}"#,
            r#"{"watchdog":{"devices":[]}}"#,
            r#"{"watchdog":{"devices":["A","A"]}}"#,
            r#"{"watchdog":{"devices":["host:5555"]}}"#,
            r#"{"watchdog":{"devices":["emulator-5554"]}}"#,
            r#"{"watchdog":{"devices":["A B"]}}"#,
            r#"{"watchdog":{"devices":[1]}}"#,
            r#"{"watchdog":{"devices":"A"}}"#,
            r#"{"watchdog":[]}"#,
            r#"{"watchdog":{"devices":[""]}}"#,
        ] {
            assert!(parse(raw.as_bytes()).is_err(), "{raw}");
        }
        let many = (0..21)
            .map(|index| format!("\"S{index}\""))
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse(format!(r#"{{"watchdog":{{"devices":[{many}]}}}}"#).as_bytes()).is_err());
        let long = "A".repeat(MAX_SERIAL_BYTES + 1);
        assert!(parse(format!(r#"{{"watchdog":{{"devices":["{long}"]}}}}"#).as_bytes()).is_err());
        let longest = "A".repeat(MAX_SERIAL_BYTES);
        assert!(parse(format!(r#"{{"watchdog":{{"devices":["{longest}"]}}}}"#).as_bytes()).is_ok());
    }

    #[test]
    fn parse_rejects_oversized_and_malformed_input() {
        assert_eq!(
            parse(&vec![b' '; MAX_CONFIG_BYTES + 1]).unwrap_err(),
            "Конфигурация слишком большая."
        );
        for raw in ["", "[]", "null", "{\"watchdog\":"] {
            assert!(parse(raw.as_bytes()).is_err());
        }
    }

    #[test]
    fn parse_errors_do_not_echo_input() {
        let error = parse(br#"{"watchdog":{"devices":["secret:5555"]}}"#).unwrap_err();
        assert!(!error.contains("secret") && !error.contains("5555"));
    }

    #[test]
    fn evaluate_battery_boundaries() {
        let limits = config(20, 45);
        let mut reading = healthy();
        assert!(evaluate(&limits, &reading).is_empty());

        reading.level = Some(20);
        assert!(evaluate(&limits, &reading).is_empty());

        reading.level = Some(19);
        assert_eq!(evaluate(&limits, &reading), vec![BATTERY_LOW]);

        reading.charging = Some(true);
        assert!(evaluate(&limits, &reading).is_empty());

        reading.charging = Some(false);
        reading.temperature_c = Some(44.9);
        assert_eq!(evaluate(&limits, &reading), vec![BATTERY_LOW]);

        reading.temperature_c = Some(45.0);
        assert_eq!(
            evaluate(&limits, &reading),
            vec![BATTERY_OVERHEAT, BATTERY_LOW]
        );

        reading.overheat = true;
        reading.temperature_c = Some(30.0);
        assert_eq!(
            evaluate(&limits, &reading),
            vec![BATTERY_OVERHEAT, BATTERY_LOW]
        );

        reading.overheat = false;
        reading.level = None;
        reading.charging = None;
        assert_eq!(evaluate(&limits, &reading), vec![BATTERY_UNKNOWN]);
    }

    #[test]
    fn evaluate_network_requires_validated_access() {
        let limits = config(15, 45);
        let mut reading = healthy();
        assert!(evaluate(&limits, &reading).is_empty());

        reading.internet = Some(false);
        assert_eq!(evaluate(&limits, &reading), vec![NETWORK_UNAVAILABLE]);

        reading.internet = None;
        assert_eq!(evaluate(&limits, &reading), vec![NETWORK_UNAVAILABLE]);

        reading.network_checked = false;
        assert!(evaluate(&limits, &reading).is_empty());
    }

    #[test]
    fn entry_is_ordered_deduplicated_and_has_no_serial() {
        let value = entry(
            1,
            &healthy(),
            vec![USB_SESSION_CHANGED, BATTERY_UNKNOWN, USB_SESSION_CHANGED],
        );
        assert_eq!(value["index"], 1);
        assert_eq!(value["level"], 80);
        assert_eq!(value["temperature_c"], 30.0);
        assert_eq!(value["charging"], false);
        assert_eq!(
            value["issues"],
            json!([BATTERY_UNKNOWN, USB_SESSION_CHANGED])
        );
        assert_eq!(value.as_object().unwrap().len(), 5);
        let text = value.to_string();
        assert!(!text.contains("serial"));
    }

    #[test]
    fn entry_reports_null_reading() {
        let value = entry(2, &Reading::default(), vec![]);
        assert_eq!(value["index"], 2);
        assert!(value["level"].is_null());
        assert!(value["temperature_c"].is_null());
        assert!(value["charging"].is_null());
        assert_eq!(value["issues"], json!([]));
    }

    #[test]
    fn every_code_has_a_canonical_position() {
        for code in [
            BATTERY_OVERHEAT,
            BATTERY_LOW,
            BATTERY_UNKNOWN,
            NETWORK_UNAVAILABLE,
            PROXY_MISMATCH,
            V2BOX_INACTIVE,
            V2BOX_MISSING,
            ADB_UNAUTHORIZED,
            USB_DISCONNECTED,
            USB_SESSION_CHANGED,
            ADB_UNAVAILABLE,
            INPUT_RECONCILE,
            INPUT_JOURNAL_UNAVAILABLE,
        ] {
            assert!(rank(code) < ORDER.len());
        }
        assert_eq!(rank("UNKNOWN_CODE"), ORDER.len());
    }
}

#[test]
fn sleep_and_clock_changes_end_poll_delay() {
    let sec = Duration::from_secs;
    assert_eq!(remaining(sec(120), sec(0), Some(sec(0))), sec(1));
    assert_eq!(remaining(sec(120), sec(2), Some(sec(10))), sec(0));
    assert_eq!(remaining(sec(120), sec(2), Some(sec(3600))), sec(0));
    assert_eq!(remaining(sec(120), sec(45), Some(sec(40))), sec(0));
    assert_eq!(remaining(sec(120), sec(1), None), sec(0));
    assert_eq!(remaining(sec(30), sec(31), Some(sec(31))), sec(0));
    assert_eq!(
        remaining(sec(5), Duration::from_millis(4900), Some(sec(4))),
        Duration::from_millis(100)
    );
    wait_for_poll(120, &AtomicBool::new(true));
}

#[test]
fn changed_binding_or_unreadable_profile_is_not_a_match() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("network-module.sqlite3");
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch(
        "CREATE TABLE phone_bindings(serial,mode,endpoint,expected_country,updated_at,cascade_id);
        INSERT INTO phone_bindings VALUES('A','http_proxy','private.local:3128','','1','');",
    )
    .unwrap();
    let result = binding_issue(&file, "A", b"", |step, _| {
        assert_eq!(step, "proxy");
        db.execute_batch("UPDATE phone_bindings SET updated_at='2',mode='direct'")
            .unwrap();
        Ok(b"private.local:3128".to_vec())
    });
    assert_eq!(result, Ok(Some(NETWORK_UNAVAILABLE)));
    assert_eq!(binding_issue(&file, "A", b"", |_, _| panic!()), Ok(None));
    db.execute_batch("PRAGMA user_version=9").unwrap();
    assert_eq!(
        binding_issue(&file, "A", b"", |_, _| panic!()),
        Ok(Some(NETWORK_UNAVAILABLE))
    );
    drop(db);
    std::fs::write(&file, b"invalid sqlite").unwrap();
    assert_eq!(
        binding_issue(&file, "A", b"", |_, _| panic!()),
        Ok(Some(NETWORK_UNAVAILABLE))
    );
    assert_eq!(std::fs::read(file).unwrap(), b"invalid sqlite");
}

#[test]
fn binding_uses_explicit_cascade_and_propagates_disconnect() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("network-module.sqlite3");
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch("CREATE TABLE phone_bindings(serial,mode,endpoint,expected_country,updated_at,cascade_id);
        INSERT INTO phone_bindings VALUES('A','http_proxy','','','1','b');
        CREATE TABLE cascade_profiles(id,updated_at,expected_country,entry_host,entry_port,is_active);
        INSERT INTO cascade_profiles VALUES('a','1','DE','first.local',3128,1),('b','1','DE','second.local',8080,0)").unwrap();
    assert_eq!(
        binding_issue(&file, "A", b"", |_, _| Ok(b"second.local:8080".to_vec())),
        Ok(None)
    );
    assert_eq!(
        binding_issue(&file, "A", b"", |_, _| Ok(b"first.local:3128".to_vec())),
        Ok(Some(PROXY_MISMATCH))
    );
    for code in [USB_SESSION_CHANGED, USB_DISCONNECTED, "CANCELLED"] {
        assert_eq!(binding_issue(&file, "A", b"", |_, _| Err(code)), Err(code));
    }
    db.execute_batch("UPDATE phone_bindings SET endpoint='invalid'")
        .unwrap();
    assert_eq!(
        binding_issue(&file, "A", b"", |_, _| panic!()),
        Ok(Some(PROXY_MISMATCH))
    );
}
