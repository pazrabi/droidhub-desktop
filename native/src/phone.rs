//! Pure Rust port of `desktop/phone_diagnostics.py` (`run_phone_diagnostics`),
//! shared by the `phone_diagnostics` and `full_diagnostics` scenarios.
//!
//! The port performs no I/O. The caller supplies a probe callback that returns
//! raw device output for a fixed set of keys (`transport`, `android_version`,
//! `boot`, `battery`, `storage`, `memory`, `network`, `frame`, `hardware`) and
//! a cancellation callback. `transport` returns an empty vector on success.
//!
//! Only the measurements and safe operator summaries produced by the Python
//! implementation are emitted. Raw network, hardware and frame payloads are
//! never retained in the result and never logged: DNS addresses, SSIDs,
//! routes, proxy addresses and feature dumps are reduced to counts and
//! booleans. The `check_control` branch of `full_diagnostics` is handled
//! separately by the caller and is therefore not part of this module.
//!
//! Parsing mirrors `desktop/readiness_usb_probe.py` (`USBReadinessProbe`) and
//! `desktop/android_network_parse.py` (`parse_connectivity`).

#[cfg(feature = "eframe")]
#[path = "measurements.rs"]
pub mod measurements;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::net::IpAddr;

/// Scenario identifiers accepted by [`run`].
pub const PHONE_DIAGNOSTICS: &str = "phone_diagnostics";
pub const FULL_DIAGNOSTICS: &str = "full_diagnostics";

/// Stable error codes.
pub const USB_DISCONNECTED: &str = "USB_DISCONNECTED";
pub const USB_SESSION_CHANGED: &str = "USB_SESSION_CHANGED";
pub const ADB_UNAUTHORIZED: &str = "ADB_UNAUTHORIZED";
pub const TIMEOUT: &str = "TIMEOUT";
pub const PROBE_FAILED: &str = "PROBE_FAILED";
pub const INVALID_FRAME: &str = "INVALID_FRAME";
pub const BATTERY_LOW: &str = "BATTERY_LOW";
pub const BOOT_INCOMPLETE: &str = "BOOT_INCOMPLETE";
pub const BATTERY_UNHEALTHY: &str = "BATTERY_UNHEALTHY";
pub const NO_DEFAULT_NETWORK: &str = "NO_DEFAULT_NETWORK";
pub const STORAGE_LOW: &str = "STORAGE_LOW";
pub const MEMORY_LOW: &str = "MEMORY_LOW";

/// Step identifiers.
pub const STEP_TRANSPORT: &str = "transport";
pub const STEP_ANDROID_VERSION: &str = "android_version";
pub const STEP_BOOT: &str = "boot";
pub const STEP_BATTERY: &str = "battery";
pub const STEP_CHECK_THRESHOLD: &str = "check_threshold";
pub const STEP_STORAGE: &str = "storage";
pub const STEP_MEMORY: &str = "memory";
pub const STEP_NETWORK: &str = "network";
pub const STEP_FRAME: &str = "frame";
pub const STEP_HARDWARE: &str = "hardware";

/// Status values.
pub const STATUS_SUCCEEDED: &str = "succeeded";
pub const STATUS_FAILED: &str = "failed";
pub const STATUS_CANCELLED: &str = "cancelled";
pub const STATUS_SKIPPED: &str = "skipped";

/// Probe keys. Each call receives exactly one of these strings.
const PROBE_TRANSPORT: &str = "transport";
const PROBE_ANDROID_VERSION: &str = "android_version";
const PROBE_BOOT: &str = "boot";
const PROBE_BATTERY: &str = "battery";
const PROBE_STORAGE: &str = "storage";
const PROBE_MEMORY: &str = "memory";
const PROBE_NETWORK: &str = "network";
const PROBE_FRAME: &str = "frame";
const PROBE_HARDWARE: &str = "hardware";

/// Check order shared with `run_phone_diagnostics`.
const CHECKS: [&str; 8] = [
    STEP_ANDROID_VERSION,
    STEP_BOOT,
    STEP_BATTERY,
    STEP_STORAGE,
    STEP_MEMORY,
    STEP_NETWORK,
    STEP_FRAME,
    STEP_HARDWARE,
];

/// Optional checks that are skipped instead of failing when unavailable.
const OPTIONAL_STEPS: [&str; 2] = [STEP_NETWORK, STEP_HARDWARE];

/// Failures that end the run early.
const TRANSPORT_ERRORS: [&str; 3] = [USB_DISCONNECTED, USB_SESSION_CHANGED, ADB_UNAUTHORIZED];

/// Codes a probe may report; anything else degrades to `PROBE_FAILED`.
const ERROR_CODES: [&str; 12] = [
    USB_DISCONNECTED,
    USB_SESSION_CHANGED,
    ADB_UNAUTHORIZED,
    TIMEOUT,
    PROBE_FAILED,
    INVALID_FRAME,
    BOOT_INCOMPLETE,
    BATTERY_UNHEALTHY,
    NO_DEFAULT_NETWORK,
    BATTERY_LOW,
    STORAGE_LOW,
    MEMORY_LOW,
];

/// Default `full_diagnostics` threshold, matching the scenario registry.
const DEFAULT_MIN_BATTERY: u8 = 20;
/// Frame budgets shared with `readiness_scenario.MAX_FRAME_PIXELS` and
/// `usb_screen.MAX_PNG_BYTES`.
const MAX_FRAME_PIXELS: u64 = 24_000_000;
const MAX_PNG_BYTES: usize = 8 * 1024 * 1024;
/// Parser limits shared with `android_network_parse`.
const MAX_INPUT_CHARS: usize = 524_288;
const MAX_LINE_CHARS: usize = 16_384;
const MAX_NETWORK_ROWS: usize = 64;
const MAX_DNS_SERVERS: usize = 16;
const KNOWN_TRANSPORTS: [&str; 5] = ["WIFI", "CELLULAR", "ETHERNET", "VPN", "BLUETOOTH"];

/// Result of one check: safe fields plus an optional failure code.
type StepOutcome = Result<(Map<String, Value>, Option<&'static str>), &'static str>;

/// Execute the phone diagnostics scenario against a synthetic probe.
///
/// `scenario` must be `phone_diagnostics` or `full_diagnostics`; both run the
/// same checks. `phone_diagnostics` only applies a battery threshold when
/// `params.min_battery` is present, while `full_diagnostics` defaults it to
/// 20 %, matching the scenario registry. `params.check_control` is ignored
/// because the caller owns that branch.
///
/// The result mirrors the Python dictionary exactly; invalid arguments are
/// reported as `{"error": "..."}` instead of raising.
pub fn run(
    scenario: &str,
    serial: &str,
    params: &Value,
    probe: impl FnMut(&str) -> Result<Vec<u8>, &'static str>,
    cancelled: impl FnMut() -> bool,
) -> Value {
    run_observed(scenario, serial, params, probe, cancelled, &mut |_| {})
}

pub(crate) fn run_observed(
    scenario: &str,
    serial: &str,
    params: &Value,
    mut probe: impl FnMut(&str) -> Result<Vec<u8>, &'static str>,
    mut cancelled: impl FnMut() -> bool,
    notify: &mut dyn FnMut(&Value),
) -> Value {
    if serial.trim().is_empty() {
        return error("serial must be a non-empty string");
    }
    match scenario {
        PHONE_DIAGNOSTICS => match min_battery_param(params, None) {
            Ok(min_battery) => run_checks(
                serial,
                min_battery,
                false,
                &mut probe,
                &mut cancelled,
                notify,
            ),
            Err(message) => error(message),
        },
        FULL_DIAGNOSTICS => match min_battery_param(params, Some(DEFAULT_MIN_BATTERY)) {
            Ok(min_battery) => run_checks(
                serial,
                min_battery,
                true,
                &mut probe,
                &mut cancelled,
                notify,
            ),
            Err(message) => error(message),
        },
        _ => error("unknown scenario"),
    }
}

fn error(message: &str) -> Value {
    json!({ "error": message })
}

fn param<'a>(params: &'a Value, name: &str) -> Option<&'a Value> {
    params.as_object().and_then(|object| object.get(name))
}

fn min_battery_param(params: &Value, default: Option<u8>) -> Result<Option<u8>, &'static str> {
    match param(params, "min_battery") {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|level| *level <= 100)
            .map(|level| Some(level as u8))
            .ok_or("min_battery must be an integer between 0 and 100"),
    }
}

fn allowed_code(code: &'static str) -> &'static str {
    if ERROR_CODES.contains(&code) {
        code
    } else {
        PROBE_FAILED
    }
}

fn fields(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn result(
    device_id: &str,
    status: &'static str,
    step: &'static str,
    code: Option<&'static str>,
    last_ok_step: Option<&'static str>,
    steps: &[Value],
    battery: Option<u8>,
) -> Value {
    json!({
        "device_id": device_id,
        "status": status,
        "step": step,
        "code": code,
        "last_ok_step": last_ok_step,
        "safe_retry": code != Some(USB_SESSION_CHANGED),
        "route": "usb",
        "steps": steps,
        "battery": battery,
    })
}

fn run_checks(
    device_id: &str,
    min_battery: Option<u8>,
    check_resources: bool,
    probe: &mut impl FnMut(&str) -> Result<Vec<u8>, &'static str>,
    cancelled: &mut impl FnMut() -> bool,
    notify: &mut dyn FnMut(&Value),
) -> Value {
    let mut steps = crate::diagnostics::Steps::new(notify);
    let mut last_ok_step: Option<&'static str> = None;
    let mut battery: Option<u8> = None;
    let mut first_failure: Option<(&'static str, &'static str)> = None;

    // Step 1: the confirmed USB transport. Any payload means success.
    if cancelled() {
        return result(
            device_id,
            STATUS_CANCELLED,
            STEP_TRANSPORT,
            None,
            last_ok_step,
            &steps,
            battery,
        );
    }
    if let Err(failure) = probe(PROBE_TRANSPORT) {
        let code = allowed_code(failure);
        if cancelled() {
            return result(
                device_id,
                STATUS_CANCELLED,
                STEP_TRANSPORT,
                None,
                last_ok_step,
                &steps,
                battery,
            );
        }
        steps.push(json!({ "id": STEP_TRANSPORT, "status": STATUS_FAILED, "code": code }));
        return result(
            device_id,
            STATUS_FAILED,
            STEP_TRANSPORT,
            Some(code),
            last_ok_step,
            &steps,
            battery,
        );
    }
    steps.push(json!({ "id": STEP_TRANSPORT, "status": STATUS_SUCCEEDED }));
    last_ok_step = Some(STEP_TRANSPORT);

    for step in CHECKS {
        if cancelled() {
            return result(
                device_id,
                STATUS_CANCELLED,
                step,
                None,
                last_ok_step,
                &steps,
                battery,
            );
        }
        let outcome = match step {
            STEP_ANDROID_VERSION => {
                probe(PROBE_ANDROID_VERSION).and_then(|raw| check_android_version(&raw))
            }
            STEP_BOOT => probe(PROBE_BOOT).and_then(|raw| check_boot(&raw)),
            STEP_BATTERY => probe(PROBE_BATTERY).and_then(|raw| check_battery(&raw)),
            STEP_STORAGE => {
                probe(PROBE_STORAGE).and_then(|raw| check_storage(&raw, check_resources))
            }
            STEP_MEMORY => probe(PROBE_MEMORY).and_then(|raw| check_memory(&raw, check_resources)),
            STEP_NETWORK => probe(PROBE_NETWORK).and_then(|raw| {
                let proxy = match probe("proxy") {
                    Ok(v) => Some(!matches!(
                        String::from_utf8_lossy(&v).trim(),
                        "" | "null" | ":0"
                    )),
                    Err(PROBE_FAILED) => None,
                    Err(code) => return Err(code),
                };
                check_network(&raw, proxy)
            }),
            STEP_FRAME => probe(PROBE_FRAME).and_then(|raw| check_frame(&raw)),
            _ => probe(PROBE_HARDWARE).and_then(|raw| check_hardware(&raw)),
        };
        let (fields, code) = match outcome {
            Ok(pair) => pair,
            Err(failure) => (Map::new(), Some(allowed_code(failure))),
        };

        if cancelled() {
            return result(
                device_id,
                STATUS_CANCELLED,
                step,
                None,
                last_ok_step,
                &steps,
                battery,
            );
        }
        if step == STEP_BATTERY {
            battery = fields
                .get("level")
                .and_then(Value::as_u64)
                .map(|level| level as u8);
        }

        if OPTIONAL_STEPS.contains(&step)
            && (code == Some(PROBE_FAILED) || (fields.is_empty() && code.is_none()))
        {
            steps.push(json!({ "id": step, "status": STATUS_SKIPPED }));
        } else if let Some(code) = code {
            let mut entry = fields;
            entry.insert("id".to_string(), json!(step));
            entry.insert("status".to_string(), json!(STATUS_FAILED));
            entry.insert("code".to_string(), json!(code));
            steps.push(Value::Object(entry));
            if first_failure.is_none() || code == USB_SESSION_CHANGED {
                first_failure = Some((step, code));
            }
            if TRANSPORT_ERRORS.contains(&code) {
                break;
            }
        } else {
            let mut entry = fields;
            entry.insert("id".to_string(), json!(step));
            entry.insert("status".to_string(), json!(STATUS_SUCCEEDED));
            steps.push(Value::Object(entry));
            last_ok_step = Some(step);
        }

        if step == STEP_BATTERY {
            if let (Some(minimum), Some(level)) = (min_battery, battery) {
                if cancelled() {
                    return result(
                        device_id,
                        STATUS_CANCELLED,
                        STEP_CHECK_THRESHOLD,
                        None,
                        last_ok_step,
                        &steps,
                        battery,
                    );
                }
                let below = level < minimum;
                let mut threshold = Map::new();
                threshold.insert("level".into(), json!(level));
                threshold.insert("minimum".into(), json!(minimum));
                threshold.insert("id".to_string(), json!(STEP_CHECK_THRESHOLD));
                threshold.insert(
                    "status".to_string(),
                    json!(if below {
                        STATUS_FAILED
                    } else {
                        STATUS_SUCCEEDED
                    }),
                );
                threshold.insert(
                    "summary".to_string(),
                    json!(format!("Заряд {level}%, минимум {minimum}%")),
                );
                if below {
                    threshold.insert("code".to_string(), json!(BATTERY_LOW));
                    if first_failure.is_none() {
                        first_failure = Some((STEP_CHECK_THRESHOLD, BATTERY_LOW));
                    }
                } else {
                    last_ok_step = Some(STEP_CHECK_THRESHOLD);
                }
                steps.push(Value::Object(threshold));
            }
        }
    }

    match first_failure {
        Some((step, code)) => result(
            device_id,
            STATUS_FAILED,
            step,
            Some(code),
            last_ok_step,
            &steps,
            battery,
        ),
        None => result(
            device_id,
            STATUS_SUCCEEDED,
            last_ok_step.unwrap_or(STEP_TRANSPORT),
            None,
            last_ok_step,
            &steps,
            battery,
        ),
    }
}

/// `getprop ro.build.version.release` -> `{"version", "summary"}`.
fn check_android_version(raw: &[u8]) -> StepOutcome {
    let text = String::from_utf8_lossy(raw);
    let version = text.trim();
    if !is_android_version(version) {
        return Err(PROBE_FAILED);
    }
    Ok((
        fields(&[
            ("version", json!(version)),
            ("summary", json!(format!("Android {version}"))),
        ]),
        None,
    ))
}

fn is_android_version(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    (1..=4).contains(&parts.len())
        && parts.iter().all(|part| {
            (1..=3).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// `getprop sys.boot_completed` -> `{"completed"}` plus `BOOT_INCOMPLETE`.
fn check_boot(raw: &[u8]) -> StepOutcome {
    let text = String::from_utf8_lossy(raw);
    let completed = match text.trim() {
        "1" => true,
        "0" | "" => false,
        _ => return Err(PROBE_FAILED),
    };
    Ok((
        fields(&[("completed", json!(completed))]),
        if completed {
            None
        } else {
            Some(BOOT_INCOMPLETE)
        },
    ))
}

struct BatteryReading {
    level: u8,
    health: Option<&'static str>,
    temperature_c: Option<f64>,
    charging: Option<bool>,
}

/// `dumpsys battery` -> level, health, temperature and charging state.
fn parse_battery(raw: &[u8]) -> Result<BatteryReading, &'static str> {
    let text = String::from_utf8_lossy(raw);
    let level = parse_battery_level(&text).ok_or(PROBE_FAILED)?;
    let health = battery_field(&text, "health", 2, false).map(|value| match value.parse::<u32>() {
        Ok(1) => "unknown",
        Ok(2) => "good",
        Ok(3) => "overheat",
        Ok(4) => "dead",
        Ok(5) => "over_voltage",
        Ok(6) => "failure",
        Ok(7) => "cold",
        _ => "unknown",
    });
    let temperature_c = battery_field(&text, "temperature", 5, true)
        .and_then(|value| value.parse::<i64>().ok())
        .map(|tenths| tenths as f64 / 10.0);
    let charging = battery_field(&text, "status", 2, false)
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|code| (2..=5).contains(code))
        .map(|code| code == 2);

    Ok(BatteryReading {
        level,
        health,
        temperature_c,
        charging,
    })
}

#[cfg(feature = "eframe")]
pub(crate) fn battery_health(raw: &[u8]) -> Option<(u8, Option<f64>, bool, bool)> {
    let b = parse_battery(raw).ok()?;
    Some((
        b.level,
        b.temperature_c,
        b.charging == Some(true),
        b.health == Some("overheat"),
    ))
}

#[cfg(feature = "eframe")]
pub(crate) fn internet_validated(raw: &[u8]) -> Option<bool> {
    parse_connectivity(&String::from_utf8_lossy(raw))
        .internet_status
        .map(|s| s == "validated")
}

fn check_battery(raw: &[u8]) -> StepOutcome {
    let reading = parse_battery(raw)?;
    let mut summary = vec![format!("{}%", reading.level)];
    if let Some(health) = reading.health {
        summary.push(battery_health_label(health).to_string());
    }
    if let Some(temperature) = reading.temperature_c {
        summary.push(format!("{temperature:.1} °C"));
    }
    if let Some(charging) = reading.charging {
        summary.push(String::from(if charging {
            "идёт зарядка"
        } else {
            "зарядка не идёт"
        }));
    }
    let code = match reading.health {
        None | Some("unknown") | Some("good") => None,
        Some(_) => Some(BATTERY_UNHEALTHY),
    };
    Ok((
        fields(&[
            ("level", json!(reading.level)),
            ("health", json!(reading.health)),
            ("temperature_c", json!(reading.temperature_c)),
            ("charging", json!(reading.charging)),
            ("summary", json!(summary.join(" · "))),
        ]),
        code,
    ))
}

fn battery_health_label(health: &str) -> &str {
    match health {
        "good" => "в норме",
        "unknown" => "состояние неизвестно",
        "overheat" => "перегрев",
        "dead" => "неисправна",
        "over_voltage" => "повышенное напряжение",
        "failure" => "сбой",
        "cold" => "переохлаждение",
        other => other,
    }
}

/// Read one `key: value` line exactly like the anchored probe regexes.
fn battery_field<'a>(text: &'a str, key: &str, max_digits: usize, signed: bool) -> Option<&'a str> {
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let line = line.trim_start_matches([' ', '\t']);
        let Some(rest) = line.strip_prefix(key) else {
            continue;
        };
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        let rest = rest.trim_start_matches([' ', '\t']);
        let start = usize::from(signed && rest.starts_with('-'));
        let digits = rest[start..].bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > max_digits {
            continue;
        }
        let end = start + digits;
        if !rest[end..]
            .bytes()
            .all(|byte| byte == b' ' || byte == b'\t')
        {
            continue;
        }
        return Some(&rest[..end]);
    }
    None
}

fn parse_battery_level(text: &str) -> Option<u8> {
    let digits = battery_field(text, "level", 3, false)?;
    let level: u32 = digits.parse().ok()?;
    (level <= 100).then_some(level as u8)
}

/// `df -k /data` -> total and free bytes of the `/data` filesystem.
const MIN_STORAGE_FREE_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB
const MIN_MEMORY_AVAILABLE_BYTES: u64 = 200 * 1024 * 1024; // 200 MiB

fn check_storage(raw: &[u8], check_threshold: bool) -> StepOutcome {
    let text = String::from_utf8_lossy(raw);
    let (total_bytes, free_bytes) = parse_storage(&text)?;
    let low = check_threshold && free_bytes < MIN_STORAGE_FREE_BYTES;
    let summary = if low {
        format!(
            "Мало места: {:.1} из {:.1} ГиБ (минимум 1.0 ГиБ)",
            free_bytes as f64 / GIB,
            total_bytes as f64 / GIB
        )
    } else {
        format!(
            "Доступно {:.1} из {:.1} ГиБ",
            free_bytes as f64 / GIB,
            total_bytes as f64 / GIB
        )
    };
    Ok((
        fields(&[
            ("total_bytes", json!(total_bytes)),
            ("free_bytes", json!(free_bytes)),
            ("summary", json!(summary)),
        ]),
        low.then_some(STORAGE_LOW),
    ))
}

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

pub(crate) fn parse_storage(text: &str) -> Result<(u64, u64), &'static str> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() < 2 {
        return Err(PROBE_FAILED);
    }
    // Skip the df header and join rows that the device wrapped.
    let joined = lines[1..].join(" ");
    let tokens: Vec<&str> = joined.split_whitespace().collect();
    if tokens.len() < 4 {
        return Err(PROBE_FAILED);
    }
    let total_kb = parse_kilobytes(tokens[1])?;
    let free_kb = parse_kilobytes(tokens[3])?;
    if total_kb == 0 || free_kb > total_kb {
        return Err(PROBE_FAILED);
    }
    Ok((
        total_kb.checked_mul(1024).ok_or(PROBE_FAILED)?,
        free_kb.checked_mul(1024).ok_or(PROBE_FAILED)?,
    ))
}

fn parse_kilobytes(token: &str) -> Result<u64, &'static str> {
    if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(PROBE_FAILED);
    }
    token.parse().map_err(|_| PROBE_FAILED)
}

/// `/proc/meminfo` -> total and available bytes.
fn check_memory(raw: &[u8], check_threshold: bool) -> StepOutcome {
    let text = String::from_utf8_lossy(raw);
    let (total_bytes, available_bytes) = parse_memory(&text)?;
    let low = check_threshold && available_bytes < MIN_MEMORY_AVAILABLE_BYTES;
    let summary = if low {
        format!(
            "Мало памяти: {:.0} МиБ из {:.1} ГиБ (минимум 200 МиБ)",
            available_bytes as f64 / (1024.0 * 1024.0),
            total_bytes as f64 / GIB
        )
    } else {
        format!(
            "Доступно {:.1} из {:.1} ГиБ",
            available_bytes as f64 / GIB,
            total_bytes as f64 / GIB
        )
    };
    Ok((
        fields(&[
            ("total_bytes", json!(total_bytes)),
            ("available_bytes", json!(available_bytes)),
            ("summary", json!(summary)),
        ]),
        low.then_some(MEMORY_LOW),
    ))
}

pub(crate) fn parse_memory(text: &str) -> Result<(u64, u64), &'static str> {
    let total_kb = meminfo_field(text, "MemTotal:").ok_or(PROBE_FAILED)?;
    if total_kb == 0 {
        return Err(PROBE_FAILED);
    }
    let available_kb = meminfo_field(text, "MemAvailable:")
        .or_else(|| meminfo_field(text, "MemFree:"))
        .ok_or(PROBE_FAILED)?;
    if available_kb > total_kb {
        return Err(PROBE_FAILED);
    }
    Ok((
        total_kb.checked_mul(1024).ok_or(PROBE_FAILED)?,
        available_kb.checked_mul(1024).ok_or(PROBE_FAILED)?,
    ))
}

fn meminfo_field(text: &str, key: &str) -> Option<u64> {
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some(rest) = line.strip_prefix(key) else {
            continue;
        };
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let rest = rest.trim_start();
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            continue;
        }
        let Ok(value) = rest[..digits].parse::<u64>() else {
            continue;
        };
        let rest = &rest[digits..];
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let rest = rest.trim_start();
        let Some(tail) = rest.strip_prefix("kB") else {
            continue;
        };
        if !tail.trim().is_empty() {
            continue;
        }
        return Some(value);
    }
    None
}

/// Safe network summary. Only counts and booleans leave this function.
fn check_network(raw: &[u8], proxy: Option<bool>) -> StepOutcome {
    let text = String::from_utf8_lossy(raw);
    let mut reading = parse_connectivity(&text);
    if reading.default_transport.is_none() {
        // The probe may return `ip route` output instead of a connectivity dump.
        if let Some(transport) = route_transport(&text) {
            reading.default_transport = Some(transport.to_string());
        }
    }
    let Some(transport) = reading.default_transport.clone() else {
        return Ok((Map::new(), None));
    };

    let mut summary = vec![network_label(&transport).to_string()];
    if let Some(status) = reading.internet_status {
        if let Some(label) = internet_label(status) {
            summary.push(label.to_string());
        }
    }
    if let Some(count) = reading.dns_servers {
        summary.push(format!("DNS-серверов: {count}"));
    }
    for (value, label) in [
        (reading.vpn, "VPN"),
        (proxy, "прокси"),
        (reading.private_dns_active, "частный DNS"),
    ] {
        if let Some(value) = value {
            summary.push(format!("{label} {}", if value { "вкл." } else { "выкл." }));
        }
    }

    let code = (transport == "NONE").then_some(NO_DEFAULT_NETWORK);
    Ok((
        fields(&[
            ("transport", json!(transport)),
            ("dns_count", json!(reading.dns_servers)),
            ("vpn", json!(reading.vpn)),
            ("proxy", json!(proxy)),
            ("private_dns", json!(reading.private_dns_active)),
            ("internet_status", json!(reading.internet_status)),
            ("summary", json!(summary.join(" · "))),
        ]),
        code,
    ))
}

fn network_label(transport: &str) -> &str {
    match transport {
        "NONE" => "нет активной сети",
        "WIFI" => "Wi-Fi",
        "CELLULAR" => "мобильная сеть",
        "ETHERNET" => "Ethernet",
        "VPN" => "VPN",
        "BLUETOOTH" => "Bluetooth",
        other => other,
    }
}

fn internet_label(status: &str) -> Option<&'static str> {
    match status {
        "validated" => Some("интернет подтверждён Android"),
        "not_validated" => Some("Android не подтвердил интернет"),
        "captive_portal" => Some("сеть требует входа через веб-страницу"),
        _ => None,
    }
}

/// `pm list features` -> declared capabilities plus manual-check placeholders.
fn check_hardware(raw: &[u8]) -> StepOutcome {
    let text = String::from_utf8_lossy(raw);
    if text.trim().is_empty() {
        return Err(PROBE_FAILED);
    }
    let mut features: Vec<&str> = Vec::new();
    for line in text.split('\n') {
        if line.starts_with("feature:") {
            let line = line.trim();
            if !features.contains(&line) {
                features.push(line);
            }
        }
    }
    if features.is_empty() {
        return Err(PROBE_FAILED);
    }
    let declared = |name: &str| features.contains(&name);
    let camera = [
        "feature:android.hardware.camera",
        "feature:android.hardware.camera.any",
        "feature:android.hardware.camera.front",
        "feature:android.hardware.camera.external",
    ]
    .iter()
    .any(|name| declared(name));

    let declared_json = json!({
        "camera": camera,
        "microphone": declared("feature:android.hardware.microphone"),
        "speakers": declared("feature:android.hardware.audio.output"),
        "wifi": declared("feature:android.hardware.wifi"),
        "bluetooth": declared("feature:android.hardware.bluetooth"),
        "touchscreen": declared("feature:android.hardware.touchscreen"),
    });
    let labels: Vec<&str> = [
        (camera, "камера"),
        (declared("feature:android.hardware.microphone"), "микрофон"),
        (
            declared("feature:android.hardware.audio.output"),
            "аудиовыход",
        ),
        (declared("feature:android.hardware.wifi"), "Wi-Fi"),
        (declared("feature:android.hardware.bluetooth"), "Bluetooth"),
        (declared("feature:android.hardware.touchscreen"), "сенсор"),
    ]
    .into_iter()
    .filter_map(|(present, label)| present.then_some(label))
    .collect();
    let summary = if labels.is_empty() {
        "Список возможностей пуст".to_string()
    } else {
        format!("Android сообщает о наличии: {}", labels.join(", "))
    };
    Ok((
        fields(&[
            ("declared", declared_json),
            (
                "manual_checks",
                json!({
                    "camera": "not_tested",
                    "microphone": "not_tested",
                    "speakers": "not_tested",
                    "touchscreen": "not_tested",
                }),
            ),
            ("summary", json!(summary)),
        ]),
        None,
    ))
}

/// Validate the screenshot and keep only its dimensions.
fn check_frame(raw: &[u8]) -> StepOutcome {
    if raw.is_empty() || raw.len() > MAX_PNG_BYTES {
        return Err(INVALID_FRAME);
    }
    let (width, height) = png_dimensions(raw).ok_or(INVALID_FRAME)?;
    let frame = image::load_from_memory_with_format(raw, image::ImageFormat::Png)
        .map_err(|_| INVALID_FRAME)?;
    if frame.width() != width || frame.height() != height {
        return Err(INVALID_FRAME);
    }
    Ok((
        fields(&[
            ("width", json!(width)),
            ("height", json!(height)),
            ("summary", json!(format!("{width} × {height} PNG"))),
        ]),
        None,
    ))
}

/// Read PNG dimensions from IHDR, rejecting frames above the pixel budget
/// before any decode happens.
fn png_dimensions(raw: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    const HEADER_LEN: usize = 8 + 4 + 4 + 4 + 4;
    if raw.len() < HEADER_LEN || &raw[..8] != SIGNATURE {
        return None;
    }
    if u32::from_be_bytes(raw[8..12].try_into().ok()?) != 13 || &raw[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(raw[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(raw[20..24].try_into().ok()?);
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_FRAME_PIXELS {
        return None;
    }
    Some((width, height))
}

/// `dumpsys connectivity` summary; mirrors `android_network_parse.parse_connectivity`.
#[derive(Default)]
struct ConnectivityReading {
    default_transport: Option<String>,
    vpn: Option<bool>,
    dns_servers: Option<usize>,
    private_dns_active: Option<bool>,
    internet_status: Option<&'static str>,
}

struct ParsedAgent {
    network_id: String,
    transports: Vec<String>,
    dns_servers: Option<usize>,
    private_dns_active: Option<bool>,
    internet_status: Option<&'static str>,
}

fn parse_connectivity(text: &str) -> ConnectivityReading {
    if text.is_empty() || text.chars().count() > MAX_INPUT_CHARS {
        return ConnectivityReading::default();
    }
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();

    let mut default_tokens: Vec<&str> = Vec::new();
    let mut current_headers: Vec<usize> = Vec::new();
    for (index, raw_line) in lines.iter().enumerate() {
        if raw_line.chars().count() > MAX_LINE_CHARS {
            return ConnectivityReading::default();
        }
        if raw_line.is_empty() || raw_line.starts_with(char::is_whitespace) {
            continue;
        }
        let stripped = raw_line.trim_end();
        if let Some(rest) = stripped.strip_prefix("Active default network:") {
            let token = rest.trim();
            if !token.is_empty() && !token.chars().any(char::is_whitespace) {
                default_tokens.push(token);
            }
        } else if stripped == "Current Networks:" {
            current_headers.push(index);
        }
    }

    let mut default_id: Option<&str> = None;
    let mut default_is_none = false;
    if default_tokens.len() == 1 {
        let token = default_tokens[0];
        if token.eq_ignore_ascii_case("none") {
            default_is_none = true;
        } else if !token.is_empty()
            && token.len() <= 20
            && token.bytes().all(|byte| byte.is_ascii_digit())
        {
            default_id = Some(token);
        }
    }

    if current_headers.len() != 1 {
        return ConnectivityReading {
            default_transport: default_is_none.then(|| "NONE".to_string()),
            ..ConnectivityReading::default()
        };
    }

    // Only the `Current Networks` section is parsed; Status, History and
    // NetworkRequests are ignored.
    let start = current_headers[0] + 1;
    let mut raw_rows: Vec<&str> = Vec::new();
    let mut section_closed_by_header = false;
    let mut primary_indent: Option<usize> = None;
    for raw_line in &lines[start..] {
        if raw_line.trim().is_empty() {
            continue;
        }
        if !raw_line.starts_with(char::is_whitespace) {
            section_closed_by_header = true;
            break;
        }
        let indent = raw_line.len() - raw_line.trim_start().len();
        let primary = *primary_indent.get_or_insert(indent);
        if indent > primary
            && raw_rows
                .last()
                .is_some_and(|row| row.starts_with("NetworkAgentInfo{"))
        {
            continue; // Requests and inactivity timers belong to the previous agent.
        }
        raw_rows.push(raw_line.trim());
        if raw_rows.len() > MAX_NETWORK_ROWS {
            return ConnectivityReading {
                default_transport: default_is_none.then(|| "NONE".to_string()),
                ..ConnectivityReading::default()
            };
        }
    }

    let mut parsed: Vec<ParsedAgent> = Vec::new();
    let mut all_rows_supported = true;
    for row in &raw_rows {
        match parse_agent_row(row) {
            Some(agent) => parsed.push(agent),
            None => all_rows_supported = false,
        }
    }

    let has_vpn = parsed
        .iter()
        .any(|agent| agent.transports.iter().any(|name| name == "VPN"));
    let vpn = if has_vpn {
        Some(true)
    } else if !all_rows_supported || !section_closed_by_header {
        None
    } else {
        Some(false)
    };

    if default_is_none {
        return ConnectivityReading {
            default_transport: Some("NONE".to_string()),
            vpn,
            ..ConnectivityReading::default()
        };
    }
    let Some(default_id) = default_id else {
        return ConnectivityReading {
            vpn,
            ..ConnectivityReading::default()
        };
    };
    let matching: Vec<&ParsedAgent> = parsed
        .iter()
        .filter(|agent| agent.network_id == default_id)
        .collect();
    let [default_row] = matching.as_slice() else {
        return ConnectivityReading {
            vpn,
            ..ConnectivityReading::default()
        };
    };
    ConnectivityReading {
        default_transport: select_transport(&default_row.transports).map(str::to_string),
        vpn,
        dns_servers: default_row.dns_servers,
        private_dns_active: default_row.private_dns_active,
        internet_status: default_row.internet_status,
    }
}

fn select_transport(transports: &[String]) -> Option<&'static str> {
    if transports.iter().any(|name| name == "VPN")
        && transports
            .iter()
            .all(|name| KNOWN_TRANSPORTS.contains(&name.as_str()))
    {
        return Some("VPN");
    }
    if let [only] = transports {
        return match only.as_str() {
            "WIFI" => Some("WIFI"),
            "CELLULAR" => Some("CELLULAR"),
            "ETHERNET" => Some("ETHERNET"),
            "VPN" => Some("VPN"),
            "BLUETOOTH" => Some("BLUETOOTH"),
            _ => None,
        };
    }
    None
}

fn parse_agent_row(line: &str) -> Option<ParsedAgent> {
    if line.chars().count() > MAX_LINE_CHARS || !is_balanced_agent(line) {
        return None;
    }
    let contents = line.strip_prefix("NetworkAgentInfo{")?;
    let network_id = network_id(contents)?;

    let network_capabilities = extract_braced(line, "nc{")?;
    let transports_field = find_value(&network_capabilities, "Transports:", b"|")?;
    let raw_transports: Vec<String> = transports_field.split('|').map(str::to_string).collect();
    if raw_transports.is_empty() || raw_transports.iter().any(String::is_empty) {
        return None;
    }

    let capabilities: Vec<&str> = find_value(&network_capabilities, "Capabilities:", b"&")
        .map(|value| value.split('&').collect())
        .unwrap_or_default();
    let internet_status = if capabilities.contains(&"CAPTIVE_PORTAL") {
        Some("captive_portal")
    } else if capabilities.contains(&"VALIDATED") {
        Some("validated")
    } else if capabilities.contains(&"INTERNET") {
        Some("not_validated")
    } else {
        None
    };

    let link_properties = extract_braced(line, "lp{");
    Some(ParsedAgent {
        network_id,
        transports: raw_transports,
        dns_servers: parse_dns_count(link_properties.as_deref()),
        private_dns_active: parse_private_dns(link_properties.as_deref()),
        internet_status,
    })
}

fn is_balanced_agent(line: &str) -> bool {
    if !line.starts_with("NetworkAgentInfo{") || !line.ends_with('}') {
        return false;
    }
    let mut depth: i32 = 0;
    for (position, character) in line.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
                if depth == 0 && position != line.len() - 1 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn network_id(contents: &str) -> Option<String> {
    if let Some(rest) = contents.strip_prefix("network{") {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        return Some(rest[..digits.min(20)].to_string());
    }
    let rest = contents.strip_prefix('[')?;
    let bytes = rest.as_bytes();
    if !bytes.first()?.is_ascii_uppercase() {
        return None;
    }
    let mut end = 1;
    while end < bytes.len()
        && end < 32
        && (bytes[end].is_ascii_uppercase() || bytes[end].is_ascii_digit() || bytes[end] == b'_')
    {
        end += 1;
    }
    // The transport token is greedy, so shorter splits are tried last.
    for split in (1..=end).rev() {
        if let Some(id) = bracketed_id(&rest[split..]) {
            return Some(id.to_string());
        }
    }
    None
}

/// Match `" - <digits>]"` at the start of `tail`.
fn bracketed_id(tail: &str) -> Option<&str> {
    let rest = tail.strip_prefix(" - ")?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 20 {
        return None;
    }
    rest[digits..].strip_prefix(']')?;
    Some(&rest[..digits])
}

fn extract_braced(text: &str, marker: &str) -> Option<String> {
    let marker_start = text.find(marker)?;
    let brace_start = marker_start + text[marker_start..].find('{')?;
    let mut depth: i32 = 0;
    for (offset, character) in text[brace_start..].char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(text[brace_start + 1..brace_start + offset].to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// Find `<key><whitespace><value>` at a word boundary and return the value run.
///
/// `extra` extends the `[A-Z0-9_]` charset the anchored probe regexes accept
/// (`|` for transports, `&` for capabilities).
fn find_value<'a>(text: &'a str, key: &str, extra: &[u8]) -> Option<&'a str> {
    let mut search = 0;
    while let Some(found) = text[search..].find(key) {
        let index = search + found;
        if word_boundary_before(text, index) {
            let rest = text[index + key.len()..].trim_start();
            let length = rest
                .bytes()
                .take_while(|byte| {
                    byte.is_ascii_uppercase()
                        || byte.is_ascii_digit()
                        || *byte == b'_'
                        || extra.contains(byte)
                })
                .count();
            if length > 0 {
                return Some(&rest[..length]);
            }
        }
        search = index + key.len();
    }
    None
}

fn parse_dns_count(link_properties: Option<&str>) -> Option<usize> {
    let body = link_properties?;
    let list = find_bracketed(body, "DnsAddresses:")?;
    let items: Vec<&str> = list
        .split(|character: char| character.is_whitespace() || character == ',')
        .filter(|item| !item.is_empty())
        .collect();
    if items.is_empty() {
        return Some(0);
    }
    if items.len() > MAX_DNS_SERVERS {
        return None;
    }
    let mut unique: BTreeSet<IpAddr> = BTreeSet::new();
    for item in items {
        let candidate = item.strip_prefix('/').unwrap_or(item);
        let (address, scope) = match candidate.split_once('%') {
            Some((address, scope)) => (address, Some(scope)),
            None => (candidate, None),
        };
        if let Some(scope) = scope {
            if scope.is_empty()
                || scope.len() > 32
                || !scope
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
            {
                return None;
            }
        }
        let address: IpAddr = address.parse().ok()?;
        if scope.is_some() && address.is_ipv4() {
            return None;
        }
        unique.insert(address);
    }
    Some(unique.len())
}

fn find_bracketed<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let mut search = 0;
    while let Some(found) = text[search..].find(key) {
        let index = search + found;
        if word_boundary_before(text, index) {
            let rest = text[index + key.len()..].trim_start();
            if let Some(rest) = rest.strip_prefix('[') {
                let end = rest.find([']', '\r', '\n']).unwrap_or(rest.len());
                return Some(&rest[..end]);
            }
        }
        search = index + key.len();
    }
    None
}

/// True when `index` starts a word (`\b` before the key).
fn word_boundary_before(text: &str, index: usize) -> bool {
    text[..index]
        .chars()
        .next_back()
        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
}

/// True when `len` bytes into `text` are not followed by a word character.
fn ends_word(text: &str, len: usize) -> bool {
    text[len..]
        .chars()
        .next()
        .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
}

/// Collect every `true`/`false` value written after `key` at a word boundary.
fn boolean_values(text: &str, key: &str) -> Vec<bool> {
    let mut values = Vec::new();
    let mut search = 0;
    while let Some(found) = text[search..].find(key) {
        let index = search + found;
        search = index + key.len();
        if !word_boundary_before(text, index) {
            continue;
        }
        let rest = text[index + key.len()..].trim_start();
        let lower = rest.to_ascii_lowercase();
        if lower.starts_with("true") && ends_word(rest, 4) {
            values.push(true);
        } else if lower.starts_with("false") && ends_word(rest, 5) {
            values.push(false);
        }
    }
    values
}

fn parse_private_dns(link_properties: Option<&str>) -> Option<bool> {
    let body = link_properties?;
    let mut seen_true = false;
    let mut seen_false = false;
    for key in ["UsePrivateDns:", "PrivateDnsActive:"] {
        for value in boolean_values(body, key) {
            if value {
                seen_true = true;
            } else {
                seen_false = true;
            }
        }
    }
    match (seen_true, seen_false) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

/// Derive a default transport from `ip route` output when the probe returns
/// route text instead of a connectivity dump.
fn route_transport(text: &str) -> Option<&'static str> {
    let mut saw_route = false;
    let mut default_device: Option<&str> = None;
    for line in text.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        saw_route |= line.split_whitespace().any(|token| token == "dev");
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.first() != Some(&"default") {
            continue;
        }
        if let Some(position) = tokens.iter().position(|token| *token == "dev") {
            default_device = tokens.get(position + 1).copied();
            break;
        }
    }
    if !saw_route {
        return None;
    }
    match default_device {
        None => Some("NONE"),
        Some(device) => device_transport(device),
    }
}

fn device_transport(device: &str) -> Option<&'static str> {
    let name = device.to_ascii_lowercase();
    if name.starts_with("wlan") {
        Some("WIFI")
    } else if ["rmnet", "ccmni", "pdp", "wwan"]
        .iter()
        .any(|prefix| name.starts_with(*prefix))
    {
        Some("CELLULAR")
    } else if name.starts_with("eth") {
        Some("ETHERNET")
    } else if ["tun", "ppp", "wg"]
        .iter()
        .any(|prefix| name.starts_with(*prefix))
    {
        Some("VPN")
    } else if ["bt-pan", "bnep"]
        .iter()
        .any(|prefix| name.starts_with(*prefix))
    {
        Some("BLUETOOTH")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// 4x2 RGB PNG used for the frame fixture.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x02, 0x08, 0x02, 0x00, 0x00, 0x00, 0xf0,
        0xca, 0xea, 0x34, 0x00, 0x00, 0x00, 0x10, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xe0,
        0x12, 0x91, 0x83, 0x23, 0x06, 0x64, 0x0e, 0x00, 0x17, 0xda, 0x01, 0xe1, 0xf9, 0xdf, 0xf8,
        0x62, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    const SAMPLE_BATTERY: &str = "Current Battery Service state:\n  AC powered: false\n  USB powered: true\n  status: 2\n  health: 2\n  level: 85\n  temperature: 295\n";
    const SAMPLE_DF: &str = "Filesystem      1K-blocks     Used Available Use% Mounted on\n/dev/block/dm-5 115245056 42100120  73144936  37% /data\n";
    const SAMPLE_MEMINFO: &str =
        "MemTotal:        7812340 kB\nMemFree:          312456 kB\nMemAvailable:    3456789 kB\n";
    const SAMPLE_CONNECTIVITY: &str = "Active default network: 100\nCurrent Networks:\n  NetworkAgentInfo{network{100} nc{Transports: WIFI Capabilities: INTERNET&VALIDATED} lp{DnsAddresses: [ /1.1.1.1,/8.8.8.8 ] UsePrivateDns: true}}\nStatus:\n";
    const SAMPLE_FEATURES: &str = "feature:android.hardware.camera\nfeature:android.hardware.microphone\nfeature:android.hardware.audio.output\nfeature:android.hardware.wifi\nfeature:android.hardware.bluetooth\nfeature:android.hardware.touchscreen\n";

    struct Fixture {
        version: String,
        boot: String,
        battery: String,
        storage: String,
        memory: String,
        network: String,
        frame: Vec<u8>,
        hardware: String,
        failure: Option<(&'static str, &'static str)>,
    }

    impl Default for Fixture {
        fn default() -> Self {
            Self {
                version: "14\n".to_string(),
                boot: "1\n".to_string(),
                battery: SAMPLE_BATTERY.to_string(),
                storage: SAMPLE_DF.to_string(),
                memory: SAMPLE_MEMINFO.to_string(),
                network: SAMPLE_CONNECTIVITY.to_string(),
                frame: PNG.to_vec(),
                hardware: SAMPLE_FEATURES.to_string(),
                failure: None,
            }
        }
    }

    fn run_fixture(
        scenario: &str,
        params: &Value,
        fixture: &Fixture,
        mut cancelled: impl FnMut() -> bool,
    ) -> Value {
        let mut probe = |key: &str| -> Result<Vec<u8>, &'static str> {
            if let Some((failed, code)) = fixture.failure {
                if failed == key {
                    return Err(code);
                }
            }
            match key {
                PROBE_TRANSPORT => Ok(Vec::new()),
                PROBE_ANDROID_VERSION => Ok(fixture.version.clone().into_bytes()),
                PROBE_BOOT => Ok(fixture.boot.clone().into_bytes()),
                PROBE_BATTERY => Ok(fixture.battery.clone().into_bytes()),
                PROBE_STORAGE => Ok(fixture.storage.clone().into_bytes()),
                PROBE_MEMORY => Ok(fixture.memory.clone().into_bytes()),
                PROBE_NETWORK => Ok(fixture.network.clone().into_bytes()),
                "proxy" => Err(PROBE_FAILED),
                PROBE_FRAME => Ok(fixture.frame.clone()),
                PROBE_HARDWARE => Ok(fixture.hardware.clone().into_bytes()),
                other => panic!("unexpected probe key: {other}"),
            }
        };
        run(scenario, "PHONE", params, &mut probe, &mut cancelled)
    }

    fn step_ids(value: &Value) -> Vec<String> {
        value["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| step["id"].as_str().unwrap().to_string())
            .collect()
    }

    fn step<'a>(value: &'a Value, id: &str) -> &'a Value {
        value["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["id"] == id)
            .unwrap()
    }

    #[test]
    fn full_run_matches_python_fixture() {
        let fixture = Fixture::default();
        let value = run_fixture(FULL_DIAGNOSTICS, &json!({}), &fixture, || false);

        assert_eq!(value["device_id"], "PHONE");
        assert_eq!(value["status"], STATUS_SUCCEEDED);
        assert_eq!(value["step"], STEP_HARDWARE);
        assert_eq!(value["code"], Value::Null);
        assert_eq!(value["last_ok_step"], STEP_HARDWARE);
        assert_eq!(value["safe_retry"], true);
        assert_eq!(value["route"], "usb");
        assert_eq!(value["battery"], 85);
        assert_eq!(
            step_ids(&value),
            [
                STEP_TRANSPORT,
                STEP_ANDROID_VERSION,
                STEP_BOOT,
                STEP_BATTERY,
                STEP_CHECK_THRESHOLD,
                STEP_STORAGE,
                STEP_MEMORY,
                STEP_NETWORK,
                STEP_FRAME,
                STEP_HARDWARE,
            ]
        );
        assert!(value["steps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|step| step["status"] == STATUS_SUCCEEDED));

        assert_eq!(step(&value, STEP_ANDROID_VERSION)["summary"], "Android 14");
        assert_eq!(step(&value, STEP_BOOT)["completed"], true);
        assert_eq!(
            step(&value, STEP_BATTERY)["summary"],
            "85% · в норме · 29.5 °C · идёт зарядка"
        );
        assert_eq!(step(&value, STEP_BATTERY)["temperature_c"], 29.5);
        assert_eq!(
            step(&value, STEP_CHECK_THRESHOLD)["summary"],
            "Заряд 85%, минимум 20%"
        );
        assert_eq!(
            step(&value, STEP_STORAGE)["summary"],
            "Доступно 69.8 из 109.9 ГиБ"
        );
        assert_eq!(step(&value, STEP_STORAGE)["total_bytes"], 118010937344u64);
        assert_eq!(step(&value, STEP_STORAGE)["free_bytes"], 74900414464u64);
        assert_eq!(
            step(&value, STEP_MEMORY)["summary"],
            "Доступно 3.3 из 7.5 ГиБ"
        );
        assert_eq!(step(&value, STEP_MEMORY)["available_bytes"], 3539751936u64);

        let network = step(&value, STEP_NETWORK);
        assert_eq!(network["transport"], "WIFI");
        assert_eq!(network["dns_count"], 2);
        assert_eq!(network["vpn"], false);
        assert_eq!(network["proxy"], Value::Null);
        assert_eq!(network["private_dns"], true);
        assert_eq!(network["internet_status"], "validated");
        assert_eq!(
            network["summary"],
            "Wi-Fi · интернет подтверждён Android · DNS-серверов: 2 · VPN выкл. · частный DNS вкл."
        );

        assert_eq!(step(&value, STEP_FRAME)["width"], 4);
        assert_eq!(step(&value, STEP_FRAME)["height"], 2);
        assert_eq!(step(&value, STEP_FRAME)["summary"], "4 × 2 PNG");

        let hardware = step(&value, STEP_HARDWARE);
        assert_eq!(hardware["declared"]["camera"], true);
        assert_eq!(hardware["declared"]["touchscreen"], true);
        assert_eq!(
            hardware["manual_checks"],
            json!({
                "camera": "not_tested",
                "microphone": "not_tested",
                "speakers": "not_tested",
                "touchscreen": "not_tested",
            })
        );
        assert_eq!(
            hardware["summary"],
            "Android сообщает о наличии: камера, микрофон, аудиовыход, Wi-Fi, Bluetooth, сенсор"
        );

        // Privacy: no serial, DNS addresses or routes may leak into the steps.
        let serialized = value["steps"].to_string();
        for secret in ["PHONE", "1.1.1.1", "8.8.8.8", "192.168"] {
            assert!(!serialized.contains(secret), "leaked {secret}");
        }
    }

    #[test]
    fn phone_diagnostics_has_no_implicit_threshold() {
        let fixture = Fixture::default();
        let phone = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);
        assert_eq!(phone["status"], STATUS_SUCCEEDED);
        assert!(!step_ids(&phone).contains(&STEP_CHECK_THRESHOLD.to_string()));
        assert_eq!(phone["last_ok_step"], STEP_HARDWARE);

        let full = run_fixture(
            FULL_DIAGNOSTICS,
            &json!({"check_control": true}),
            &fixture,
            || false,
        );
        assert_eq!(step_ids(&full)[4], STEP_CHECK_THRESHOLD);
        assert_eq!(full["status"], STATUS_SUCCEEDED);
    }

    #[test]
    fn low_battery_threshold_fails_but_keeps_running() {
        let fixture = Fixture::default();
        let value = run_fixture(
            FULL_DIAGNOSTICS,
            &json!({"min_battery": 90}),
            &fixture,
            || false,
        );

        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_CHECK_THRESHOLD);
        assert_eq!(value["code"], BATTERY_LOW);
        assert_eq!(value["last_ok_step"], STEP_HARDWARE);
        assert_eq!(value["battery"], 85);
        let ids = step_ids(&value);
        assert_eq!(ids[4], STEP_CHECK_THRESHOLD);
        assert_eq!(ids.len(), 10);
        assert_eq!(step(&value, STEP_CHECK_THRESHOLD)["status"], STATUS_FAILED);
        assert_eq!(step(&value, STEP_CHECK_THRESHOLD)["code"], BATTERY_LOW);
    }

    #[test]
    fn transport_failure_stops_immediately() {
        for code in [
            USB_DISCONNECTED,
            ADB_UNAUTHORIZED,
            PROBE_FAILED,
            USB_SESSION_CHANGED,
        ] {
            let fixture = Fixture {
                failure: Some((PROBE_TRANSPORT, code)),
                ..Fixture::default()
            };
            let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);
            assert_eq!(value["status"], STATUS_FAILED);
            assert_eq!(value["step"], STEP_TRANSPORT);
            assert_eq!(value["code"], code);
            assert_eq!(value["last_ok_step"], Value::Null);
            assert_eq!(value["battery"], Value::Null);
            assert_eq!(step_ids(&value), [STEP_TRANSPORT]);
            assert_eq!(
                value["safe_retry"],
                code != USB_SESSION_CHANGED,
                "safe_retry for {code}"
            );
        }
    }

    #[test]
    fn unknown_probe_code_degrades_to_probe_failed() {
        let fixture = Fixture {
            failure: Some((PROBE_BOOT, "SOMETHING_ELSE")),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);
        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_BOOT);
        assert_eq!(value["code"], PROBE_FAILED);
    }

    #[test]
    fn required_failures_do_not_stop_independent_checks() {
        let fixture = Fixture {
            version: "invalid-version\n".to_string(),
            frame: b"not-a-png".to_vec(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);

        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_ANDROID_VERSION);
        assert_eq!(value["code"], PROBE_FAILED);
        assert_eq!(value["battery"], 85);
        assert_eq!(value["last_ok_step"], STEP_HARDWARE);
        assert_eq!(step(&value, STEP_ANDROID_VERSION)["status"], STATUS_FAILED);
        assert_eq!(step(&value, STEP_FRAME)["status"], STATUS_FAILED);
        assert_eq!(step(&value, STEP_FRAME)["code"], INVALID_FRAME);
        assert_eq!(step(&value, STEP_BOOT)["status"], STATUS_SUCCEEDED);
        assert_eq!(step(&value, STEP_MEMORY)["status"], STATUS_SUCCEEDED);
    }

    #[test]
    fn session_change_stops_and_disables_retry() {
        let fixture = Fixture {
            failure: Some((PROBE_ANDROID_VERSION, USB_SESSION_CHANGED)),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);
        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_ANDROID_VERSION);
        assert_eq!(value["code"], USB_SESSION_CHANGED);
        assert_eq!(value["safe_retry"], false);
        assert_eq!(value["last_ok_step"], STEP_TRANSPORT);
        assert_eq!(step_ids(&value), [STEP_TRANSPORT, STEP_ANDROID_VERSION]);
    }

    #[test]
    fn unavailable_optional_checks_are_skipped() {
        let fixture = Fixture {
            network: String::new(),
            hardware: String::new(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);

        assert_eq!(value["status"], STATUS_SUCCEEDED);
        assert_eq!(step(&value, STEP_NETWORK)["status"], STATUS_SKIPPED);
        assert_eq!(step(&value, STEP_HARDWARE)["status"], STATUS_SKIPPED);
        assert_eq!(value["step"], STEP_FRAME);
        assert_eq!(value["last_ok_step"], STEP_FRAME);
    }

    #[test]
    fn optional_probe_failure_is_skipped_but_timeout_fails() {
        let skipped = Fixture {
            failure: Some((PROBE_NETWORK, PROBE_FAILED)),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &skipped, || false);
        assert_eq!(step(&value, STEP_NETWORK)["status"], STATUS_SKIPPED);
        assert_eq!(value["status"], STATUS_SUCCEEDED);

        let timed_out = Fixture {
            failure: Some((PROBE_HARDWARE, TIMEOUT)),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &timed_out, || false);
        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_HARDWARE);
        assert_eq!(value["code"], TIMEOUT);
    }

    #[test]
    fn cancellation_stops_before_boot_like_python() {
        let calls = Cell::new(0);
        let fixture = Fixture::default();
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || {
            calls.set(calls.get() + 1);
            calls.get() >= 4
        });

        assert_eq!(value["status"], STATUS_CANCELLED);
        assert_eq!(value["step"], STEP_BOOT);
        assert_eq!(value["code"], Value::Null);
        assert_eq!(step_ids(&value), [STEP_TRANSPORT, STEP_ANDROID_VERSION]);
    }

    #[test]
    fn cancellation_before_transport_reports_transport_step() {
        let fixture = Fixture::default();
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || true);
        assert_eq!(value["status"], STATUS_CANCELLED);
        assert_eq!(value["step"], STEP_TRANSPORT);
        assert!(step_ids(&value).is_empty());
        assert_eq!(value["battery"], Value::Null);
    }

    #[test]
    fn wrapped_df_and_memfree_fallback_are_parsed() {
        let fixture = Fixture {
            storage: "Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/block/platform/soc/by-name/userdata\n  100000 40000 60000 40% /data\n".to_string(),
            memory: "MemTotal:        4000000 kB\nMemFree:         1000000 kB\n".to_string(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);

        assert_eq!(step(&value, STEP_STORAGE)["total_bytes"], 102400000u64);
        assert_eq!(step(&value, STEP_STORAGE)["free_bytes"], 61440000u64);
        assert_eq!(
            step(&value, STEP_STORAGE)["summary"],
            "Доступно 0.1 из 0.1 ГиБ"
        );
        assert_eq!(step(&value, STEP_MEMORY)["total_bytes"], 4096000000u64);
        assert_eq!(step(&value, STEP_MEMORY)["available_bytes"], 1024000000u64);
        assert_eq!(
            step(&value, STEP_MEMORY)["summary"],
            "Доступно 1.0 из 3.8 ГиБ"
        );
    }

    #[test]
    fn reports_battery_fault_and_missing_default_network() {
        let fixture = Fixture {
            battery: SAMPLE_BATTERY.replace("health: 2", "health: 3"),
            network: "Active default network: none\nCurrent Networks:\nStatus:\n".to_string(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);

        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_BATTERY);
        assert_eq!(value["code"], BATTERY_UNHEALTHY);
        assert_eq!(value["battery"], 85);
        assert_eq!(step(&value, STEP_BATTERY)["health"], "overheat");
        assert_eq!(
            step(&value, STEP_BATTERY)["summary"],
            "85% · перегрев · 29.5 °C · идёт зарядка"
        );
        assert_eq!(step(&value, STEP_NETWORK)["code"], NO_DEFAULT_NETWORK);
        assert_eq!(step(&value, STEP_NETWORK)["transport"], "NONE");
        assert_eq!(step(&value, STEP_NETWORK)["dns_count"], Value::Null);
        assert_eq!(
            step(&value, STEP_NETWORK)["summary"],
            "нет активной сети · VPN выкл."
        );
        assert_eq!(step(&value, STEP_FRAME)["status"], STATUS_SUCCEEDED);
    }

    #[test]
    fn ip_route_output_yields_transport_only() {
        let fixture = Fixture {
            network: "default via 192.168.1.1 dev wlan0 proto dhcp src 192.168.1.5 metric 300\n192.168.1.0/24 dev wlan0 proto kernel scope link src 192.168.1.5\n".to_string(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);

        let network = step(&value, STEP_NETWORK);
        assert_eq!(network["status"], STATUS_SUCCEEDED);
        assert_eq!(network["transport"], "WIFI");
        assert_eq!(network["dns_count"], Value::Null);
        assert_eq!(network["summary"], "Wi-Fi");
        assert!(!network.to_string().contains("192.168"));

        let cellular = Fixture {
            network: "default via 10.0.0.1 dev rmnet_data0\n".to_string(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &cellular, || false);
        assert_eq!(step(&value, STEP_NETWORK)["transport"], "CELLULAR");

        let offline = Fixture {
            network: "192.168.1.0/24 dev wlan0 proto kernel scope link\n".to_string(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &offline, || false);
        assert_eq!(step(&value, STEP_NETWORK)["transport"], "NONE");
        assert_eq!(step(&value, STEP_NETWORK)["code"], NO_DEFAULT_NETWORK);
    }

    #[test]
    fn connectivity_parsing_handles_vpn_and_ambiguous_rows() {
        let vpn = Fixture {
            network: "Active default network: 7\nCurrent Networks:\n  NetworkAgentInfo{network{7} nc{Transports: VPN} lp{UsePrivateDns: false}}\nStatus:\n".to_string(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &vpn, || false);
        assert_eq!(step(&value, STEP_NETWORK)["transport"], "VPN");
        assert_eq!(step(&value, STEP_NETWORK)["vpn"], true);
        assert_eq!(step(&value, STEP_NETWORK)["private_dns"], false);

        // Two rows with the same id are ambiguous: transport stays unknown.
        let ambiguous = Fixture {
            network: "Active default network: 7\nCurrent Networks:\n  NetworkAgentInfo{network{7} nc{Transports: WIFI}}\n  NetworkAgentInfo{network{7} nc{Transports: WIFI}}\nStatus:\n".to_string(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &ambiguous, || false);
        assert_eq!(step(&value, STEP_NETWORK)["status"], STATUS_SKIPPED);

        // Multi-transport rows are not a single known transport.
        let mixed = Fixture {
            network: "Active default network: 7\nCurrent Networks:\n  NetworkAgentInfo{network{7} nc{Transports: WIFI|CELLULAR}}\nStatus:\n".to_string(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &mixed, || false);
        assert_eq!(step(&value, STEP_NETWORK)["status"], STATUS_SKIPPED);

        // Unsupported rows leave the VPN state undetermined.
        let unknown = Fixture {
            network: "Active default network: 7\nCurrent Networks:\n  NetworkAgentInfo{garbage\nStatus:\n".to_string(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &unknown, || false);
        assert_eq!(step(&value, STEP_NETWORK)["status"], STATUS_SKIPPED);
    }

    #[test]
    fn oversized_frame_is_rejected_before_decode() {
        let mut header = b"\x89PNG\r\n\x1a\n".to_vec();
        header.extend_from_slice(&13u32.to_be_bytes());
        header.extend_from_slice(b"IHDR");
        header.extend_from_slice(&10_000u32.to_be_bytes());
        header.extend_from_slice(&3_000u32.to_be_bytes());
        header.extend_from_slice(&[8, 2, 0, 0, 0]);
        header.extend_from_slice(&[0, 0, 0, 0]);

        let fixture = Fixture {
            frame: header,
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);
        assert_eq!(step(&value, STEP_FRAME)["code"], INVALID_FRAME);
        assert_eq!(value["step"], STEP_FRAME);
    }

    #[test]
    fn empty_frame_is_rejected() {
        let fixture = Fixture {
            frame: Vec::new(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);
        assert_eq!(step(&value, STEP_FRAME)["code"], INVALID_FRAME);
    }

    #[test]
    fn boot_incomplete_is_reported() {
        let fixture = Fixture {
            boot: "0\n".to_string(),
            ..Fixture::default()
        };
        let value = run_fixture(PHONE_DIAGNOSTICS, &json!({}), &fixture, || false);
        assert_eq!(step(&value, STEP_BOOT)["status"], STATUS_FAILED);
        assert_eq!(step(&value, STEP_BOOT)["code"], BOOT_INCOMPLETE);
        assert_eq!(step(&value, STEP_BOOT)["completed"], false);
        assert_eq!(value["step"], STEP_BOOT);
    }

    #[test]
    fn argument_validation() {
        let fixture = Fixture::default();
        assert_eq!(
            run_fixture(
                PHONE_DIAGNOSTICS,
                &json!({"min_battery": 101}),
                &fixture,
                || false
            ),
            json!({"error": "min_battery must be an integer between 0 and 100"})
        );
        assert_eq!(
            run_fixture(
                FULL_DIAGNOSTICS,
                &json!({"min_battery": "90"}),
                &fixture,
                || false
            ),
            json!({"error": "min_battery must be an integer between 0 and 100"})
        );
        assert_eq!(
            run_fixture("readiness", &json!({}), &fixture, || false),
            json!({"error": "unknown scenario"})
        );

        let mut probe = |_: &str| -> Result<Vec<u8>, &'static str> { Ok(Vec::new()) };
        assert_eq!(
            run(FULL_DIAGNOSTICS, "   ", &json!({}), &mut probe, || false),
            json!({"error": "serial must be a non-empty string"})
        );
    }
}

pub fn vpn_active(raw: &[u8]) -> Option<bool> {
    parse_connectivity(&String::from_utf8_lossy(raw)).vpn
}
pub fn network_summary(raw: &[u8], proxy: Option<&[u8]>) -> Option<String> {
    network_status(raw, proxy).map(|s| s.0)
}
pub fn network_status(raw: &[u8], proxy: Option<&[u8]>) -> Option<(String, Option<bool>)> {
    let enabled = proxy.map(|v| !matches!(String::from_utf8_lossy(v).trim(), "" | "null" | ":0"));
    let (fields, code) = check_network(raw, enabled).ok()?;
    let validated = if code == Some(NO_DEFAULT_NETWORK) {
        Some(false)
    } else {
        fields
            .get("internet_status")
            .and_then(Value::as_str)
            .map(|s| s == "validated")
    };
    Some((fields.get("summary")?.as_str()?.to_owned(), validated))
}
#[test]
fn summary_excludes_addresses() {
    let s = network_summary(
        b"default via 10.1.1.1 dev wlan0",
        Some(b"private.local:3128"),
    )
    .unwrap();
    assert!(s.contains("прокси вкл.") && !s.contains("private") && !s.contains("10.1"));
    assert!(network_summary(b"", None).is_none());
}
