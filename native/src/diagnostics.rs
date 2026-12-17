//! Pure Rust port of the USB scenario checks.
//!
//! Mirrors `desktop/readiness_scenario.py` (`run_readiness`,
//! `run_usb_diagnostics`) and `desktop/package_check.py`
//! (`run_package_check`) without performing any I/O. The caller supplies a
//! probe callback that returns raw device output for a fixed set of keys:
//! `transport`, `android_version`, `battery`, `frame`, `installed_app`.

use serde_json::{json, Map, Value};

/// Scenario identifiers accepted by [`run`].
pub const READINESS: &str = "readiness";
pub const USB_DIAGNOSTICS: &str = "usb_diagnostics";
pub const PACKAGE_CHECK: &str = "package_check";

/// Stable error codes.
pub const USB_DISCONNECTED: &str = "USB_DISCONNECTED";
pub const USB_SESSION_CHANGED: &str = "USB_SESSION_CHANGED";
pub const ADB_UNAUTHORIZED: &str = "ADB_UNAUTHORIZED";
pub const TIMEOUT: &str = "TIMEOUT";
pub const PROBE_FAILED: &str = "PROBE_FAILED";
pub const BATTERY_LOW: &str = "BATTERY_LOW";
pub const INVALID_FRAME: &str = "INVALID_FRAME";
pub const APP_NOT_INSTALLED: &str = "APP_NOT_INSTALLED";

/// Step identifiers.
pub const STEP_TRANSPORT: &str = "transport";
pub const STEP_ANDROID_VERSION: &str = "android_version";
pub const STEP_BATTERY: &str = "battery";
pub const STEP_CHECK_THRESHOLD: &str = "check_threshold";
pub const STEP_FRAME: &str = "frame";
pub const STEP_INSTALLED_APP: &str = "installed_app";

/// Status values.
pub const STATUS_SUCCEEDED: &str = "succeeded";
pub const STATUS_FAILED: &str = "failed";
pub const STATUS_CANCELLED: &str = "cancelled";

/// Probe keys. Each call receives exactly one of these strings.
const PROBE_TRANSPORT: &str = "transport";
const PROBE_ANDROID_VERSION: &str = "android_version";
const PROBE_BATTERY: &str = "battery";
const PROBE_FRAME: &str = "frame";
const PROBE_INSTALLED_APP: &str = "installed_app";

/// Default readiness threshold, matching the scenario registry.
const DEFAULT_MIN_BATTERY: u8 = 20;
/// Default package, matching the scenario registry.
const DEFAULT_PACKAGE: &str = "com.android.settings";
/// Frame pixel budget shared with `readiness_scenario.MAX_FRAME_PIXELS`.
const MAX_FRAME_PIXELS: u64 = 24_000_000;
/// Package name limit shared with `ANDROID_PACKAGE_ID`.
const MAX_PACKAGE_LEN: usize = 225;
const MIN_PACKAGE_LEN: usize = 3;

/// Execute one scenario against a synthetic probe.
///
/// `probe` receives one of `transport`, `android_version`, `battery`, `frame`
/// or `installed_app` and returns raw bytes (an arbitrary success payload for
/// `transport`, raw `getprop` text, raw `dumpsys battery` text, PNG bytes or
/// raw `pm list packages` text). Errors are stable probe codes.
///
/// `cancelled` is consulted at the same points as the Python implementation.
/// The result mirrors the Python dictionaries exactly; invalid arguments are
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
        READINESS => match min_battery_param(params) {
            Ok(min_battery) => run_usb_checks(
                serial,
                Some(min_battery),
                false,
                &mut probe,
                &mut cancelled,
                notify,
            ),
            Err(message) => error(message),
        },
        USB_DIAGNOSTICS => match check_frame_param(params) {
            Ok(check_frame) => run_usb_checks(
                serial,
                None,
                check_frame,
                &mut probe,
                &mut cancelled,
                notify,
            ),
            Err(message) => error(message),
        },
        PACKAGE_CHECK => match package_param(params) {
            Ok(package) => run_package_check(serial, package, &mut probe, &mut cancelled, notify),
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

fn min_battery_param(params: &Value) -> Result<u8, &'static str> {
    match param(params, "min_battery") {
        None => Ok(DEFAULT_MIN_BATTERY),
        Some(value) => value
            .as_u64()
            .filter(|level| *level <= 100)
            .map(|level| level as u8)
            .ok_or("min_battery must be an integer between 0 and 100"),
    }
}

fn check_frame_param(params: &Value) -> Result<bool, &'static str> {
    match param(params, "check_frame") {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err("check_frame must be a boolean"),
    }
}

fn package_param(params: &Value) -> Result<&str, &'static str> {
    match param(params, "package") {
        None => Ok(DEFAULT_PACKAGE),
        Some(Value::String(package)) => Ok(package),
        Some(_) => Err("package must be text"),
    }
}

fn probe_code(code: &'static str) -> &'static str {
    match code {
        USB_DISCONNECTED | USB_SESSION_CHANGED | ADB_UNAUTHORIZED | TIMEOUT | PROBE_FAILED
        | INVALID_FRAME => code,
        _ => PROBE_FAILED,
    }
}

#[allow(clippy::too_many_arguments)]
fn usb_result(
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

#[allow(clippy::too_many_arguments)]
fn probe_failure(
    device_id: &str,
    min_battery: Option<u8>,
    step: &'static str,
    error: &'static str,
    last_ok_step: Option<&'static str>,
    steps: &mut Steps<'_>,
    battery: Option<u8>,
    cancelled: &mut impl FnMut() -> bool,
) -> Value {
    if min_battery.is_none() && cancelled() {
        return usb_result(
            device_id,
            STATUS_CANCELLED,
            step,
            None,
            last_ok_step,
            steps,
            battery,
        );
    }
    let code = probe_code(error);
    steps.push(json!({ "id": step, "status": STATUS_FAILED }));
    usb_result(
        device_id,
        STATUS_FAILED,
        step,
        Some(code),
        last_ok_step,
        steps,
        battery,
    )
}

fn run_usb_checks(
    device_id: &str,
    min_battery: Option<u8>,
    check_frame: bool,
    probe: &mut impl FnMut(&str) -> Result<Vec<u8>, &'static str>,
    cancelled: &mut impl FnMut() -> bool,
    notify: &mut dyn FnMut(&Value),
) -> Value {
    let mut steps = crate::diagnostics::Steps::new(notify);
    let mut last_ok_step: Option<&'static str> = None;
    let mut battery: Option<u8> = None;

    // Step 1: transport
    if cancelled() {
        return usb_result(
            device_id,
            STATUS_CANCELLED,
            STEP_TRANSPORT,
            None,
            last_ok_step,
            &steps,
            battery,
        );
    }
    if let Err(error) = probe(PROBE_TRANSPORT) {
        return probe_failure(
            device_id,
            min_battery,
            STEP_TRANSPORT,
            error,
            last_ok_step,
            &mut steps,
            battery,
            cancelled,
        );
    }
    steps.push(json!({ "id": STEP_TRANSPORT, "status": STATUS_SUCCEEDED }));
    last_ok_step = Some(STEP_TRANSPORT);

    // Step 2: android_version
    if cancelled() {
        return usb_result(
            device_id,
            STATUS_CANCELLED,
            STEP_ANDROID_VERSION,
            None,
            last_ok_step,
            &steps,
            battery,
        );
    }
    let version = match probe(PROBE_ANDROID_VERSION)
        .and_then(|raw| android_version(&raw, min_battery.is_none()))
    {
        Ok(version) => version,
        Err(error) => {
            return probe_failure(
                device_id,
                min_battery,
                STEP_ANDROID_VERSION,
                error,
                last_ok_step,
                &mut steps,
                battery,
                cancelled,
            )
        }
    };
    steps.push(json!({
        "id": STEP_ANDROID_VERSION,
        "status": STATUS_SUCCEEDED,
        "version": version,
        "value": version,
    }));
    last_ok_step = Some(STEP_ANDROID_VERSION);

    // Step 3: battery
    if cancelled() {
        return usb_result(
            device_id,
            STATUS_CANCELLED,
            STEP_BATTERY,
            None,
            last_ok_step,
            &steps,
            battery,
        );
    }
    let level =
        match probe(PROBE_BATTERY).and_then(|raw| parse_battery_level(&raw).ok_or(PROBE_FAILED)) {
            Ok(level) => level,
            Err(error) => {
                return probe_failure(
                    device_id,
                    min_battery,
                    STEP_BATTERY,
                    error,
                    last_ok_step,
                    &mut steps,
                    battery,
                    cancelled,
                )
            }
        };
    battery = Some(level);
    steps.push(json!({
        "id": STEP_BATTERY,
        "status": STATUS_SUCCEEDED,
        "battery": level,
        "level": level,
        "value": level,
    }));
    last_ok_step = Some(STEP_BATTERY);

    let Some(minimum) = min_battery else {
        // Diagnostics without a threshold: optional frame check.
        if !check_frame {
            let status = if cancelled() {
                STATUS_CANCELLED
            } else {
                STATUS_SUCCEEDED
            };
            return usb_result(
                device_id,
                status,
                STEP_BATTERY,
                None,
                last_ok_step,
                &steps,
                battery,
            );
        }
        if cancelled() {
            return usb_result(
                device_id,
                STATUS_CANCELLED,
                STEP_FRAME,
                None,
                last_ok_step,
                &steps,
                battery,
            );
        }
        let (width, height) =
            match probe(PROBE_FRAME).and_then(|raw| frame_dimensions(&raw).ok_or(INVALID_FRAME)) {
                Ok(size) => size,
                Err(error) => {
                    return probe_failure(
                        device_id,
                        min_battery,
                        STEP_FRAME,
                        error,
                        last_ok_step,
                        &mut steps,
                        battery,
                        cancelled,
                    )
                }
            };
        if cancelled() {
            return usb_result(
                device_id,
                STATUS_CANCELLED,
                STEP_FRAME,
                None,
                last_ok_step,
                &steps,
                battery,
            );
        }
        steps.push(json!({
            "id": STEP_FRAME,
            "status": STATUS_SUCCEEDED,
            "width": width,
            "height": height,
        }));
        return usb_result(
            device_id,
            STATUS_SUCCEEDED,
            STEP_FRAME,
            None,
            Some(STEP_FRAME),
            &steps,
            battery,
        );
    };

    // Step 4: check_threshold
    if cancelled() {
        return usb_result(
            device_id,
            STATUS_CANCELLED,
            STEP_CHECK_THRESHOLD,
            None,
            last_ok_step,
            &steps,
            battery,
        );
    }
    if level < minimum {
        steps.push(json!({ "id": STEP_CHECK_THRESHOLD, "status": STATUS_FAILED }));
        return usb_result(
            device_id,
            STATUS_FAILED,
            STEP_CHECK_THRESHOLD,
            Some(BATTERY_LOW),
            last_ok_step,
            &steps,
            battery,
        );
    }
    steps.push(json!({ "id": STEP_CHECK_THRESHOLD, "status": STATUS_SUCCEEDED }));
    usb_result(
        device_id,
        STATUS_SUCCEEDED,
        STEP_CHECK_THRESHOLD,
        None,
        Some(STEP_CHECK_THRESHOLD),
        &steps,
        battery,
    )
}

fn android_version(raw: &[u8], require_numeric: bool) -> Result<String, &'static str> {
    let text = String::from_utf8_lossy(raw);
    let version = text.trim();
    if version.is_empty() || (require_numeric && !is_version_number(version)) {
        return Err(PROBE_FAILED);
    }
    Ok(version.to_string())
}

fn is_version_number(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    (1..=4).contains(&parts.len())
        && parts.iter().all(|part| {
            (1..=3).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// Parse `dumpsys battery` output exactly like `USBReadinessProbe`.
pub fn parse_battery_level(raw: &[u8]) -> Option<u8> {
    let text = String::from_utf8_lossy(raw);
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let line = line.trim_start_matches([' ', '\t']);
        let Some(rest) = line.strip_prefix("level:") else {
            continue;
        };
        let rest = rest.trim_start_matches([' ', '\t']);
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > 3 {
            continue;
        }
        let tail = &rest[digits..];
        if !tail.bytes().all(|byte| byte == b' ' || byte == b'\t') {
            continue;
        }
        let level: u32 = rest[..digits].parse().ok()?;
        return if level <= 100 {
            Some(level as u8)
        } else {
            None
        };
    }
    None
}

/// Read PNG dimensions from the IHDR chunk without decoding pixel data.
fn png_dimensions(raw: &[u8]) -> Option<(u32, u32)> {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    const HEADER_LEN: usize = 8 + 4 + 4 + 4 + 4;
    if raw.len() < HEADER_LEN || &raw[..8] != SIGNATURE.as_slice() {
        return None;
    }
    let length = u32::from_be_bytes(raw[8..12].try_into().ok()?);
    if length != 13 || &raw[12..16] != b"IHDR".as_slice() {
        return None;
    }
    let width = u32::from_be_bytes(raw[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(raw[20..24].try_into().ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    if u64::from(width) * u64::from(height) > MAX_FRAME_PIXELS {
        return None;
    }
    Some((width, height))
}

/// Validate and decode a PNG, returning its dimensions.
fn frame_dimensions(raw: &[u8]) -> Option<(u32, u32)> {
    let (width, height) = png_dimensions(raw)?;
    let frame = image::load_from_memory_with_format(raw, image::ImageFormat::Png).ok()?;
    if frame.width() != width || frame.height() != height {
        return None;
    }
    Some((width, height))
}

fn is_android_package(package: &str) -> bool {
    if package.len() < MIN_PACKAGE_LEN || package.len() > MAX_PACKAGE_LEN {
        return false;
    }
    let mut segments = 0;
    for segment in package.split('.') {
        let bytes = segment.as_bytes();
        if bytes.is_empty() {
            return false;
        }
        if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
            return false;
        }
        if !bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        {
            return false;
        }
        segments += 1;
    }
    segments >= 2
}

/// Mirror of `USBReadinessProbe.package_installed`.
fn parse_installed_app(raw: &[u8], package: &str) -> Result<bool, &'static str> {
    if !is_android_package(package) {
        return Err(PROBE_FAILED);
    }
    let text = String::from_utf8_lossy(raw);
    if !text
        .lines()
        .all(|line| line.is_empty() || line.starts_with("package:"))
    {
        return Err(PROBE_FAILED);
    }
    Ok(text
        .lines()
        .any(|line| line.strip_prefix("package:") == Some(package)))
}

#[allow(clippy::too_many_arguments)]
fn package_result(
    device_id: &str,
    steps: &[Value],
    step: Option<&'static str>,
    status: &'static str,
    code: Option<&'static str>,
    include_code: bool,
    last_ok_step: Option<&'static str>,
) -> Value {
    let mut object = Map::new();
    object.insert("device_id".to_string(), json!(device_id));
    object.insert("route".to_string(), json!("usb"));
    object.insert("steps".to_string(), json!(steps));
    object.insert(
        "safe_retry".to_string(),
        json!(code != Some(USB_SESSION_CHANGED)),
    );
    object.insert("status".to_string(), json!(status));
    if let Some(step) = step {
        object.insert("step".to_string(), json!(step));
    }
    if include_code {
        object.insert("code".to_string(), json!(code));
    }
    if let Some(last_ok_step) = last_ok_step {
        object.insert("last_ok_step".to_string(), json!(last_ok_step));
    }
    Value::Object(object)
}

fn probe_error_code(error: &'static str) -> &'static str {
    if error.is_empty() {
        PROBE_FAILED
    } else {
        error
    }
}

fn run_package_check(
    device_id: &str,
    package: &str,
    probe: &mut impl FnMut(&str) -> Result<Vec<u8>, &'static str>,
    cancelled: &mut impl FnMut() -> bool,
    notify: &mut dyn FnMut(&Value),
) -> Value {
    let mut steps = crate::diagnostics::Steps::new(notify);

    if cancelled() {
        return package_result(device_id, &steps, None, STATUS_CANCELLED, None, false, None);
    }

    let transport = probe(PROBE_TRANSPORT);
    if let Err(error) = transport {
        let code = probe_error_code(error);
        steps.push(json!({
            "id": STEP_TRANSPORT,
            "status": STATUS_FAILED,
            "code": code,
        }));
        return package_result(
            device_id,
            &steps,
            Some(STEP_TRANSPORT),
            STATUS_FAILED,
            Some(code),
            true,
            None,
        );
    }
    steps.push(json!({ "id": STEP_TRANSPORT, "status": STATUS_SUCCEEDED }));

    if cancelled() {
        return package_result(
            device_id,
            &steps,
            Some(STEP_INSTALLED_APP),
            STATUS_CANCELLED,
            None,
            true,
            Some(STEP_TRANSPORT),
        );
    }

    // The Python probe rejects a malformed package before touching adb.
    let installed = if is_android_package(package) {
        probe(PROBE_INSTALLED_APP).and_then(|raw| parse_installed_app(&raw, package))
    } else {
        Err(PROBE_FAILED)
    };
    match installed {
        Ok(true) => {
            steps.push(json!({ "id": STEP_INSTALLED_APP, "status": STATUS_SUCCEEDED }));
            package_result(
                device_id,
                &steps,
                Some(STEP_INSTALLED_APP),
                STATUS_SUCCEEDED,
                None,
                true,
                Some(STEP_INSTALLED_APP),
            )
        }
        Ok(false) => {
            steps.push(json!({
                "id": STEP_INSTALLED_APP,
                "status": STATUS_FAILED,
                "code": APP_NOT_INSTALLED,
            }));
            package_result(
                device_id,
                &steps,
                Some(STEP_INSTALLED_APP),
                STATUS_FAILED,
                Some(APP_NOT_INSTALLED),
                true,
                Some(STEP_TRANSPORT),
            )
        }
        Err(error) => {
            let code = probe_error_code(error);
            steps.push(json!({
                "id": STEP_INSTALLED_APP,
                "status": STATUS_FAILED,
                "code": code,
            }));
            package_result(
                device_id,
                &steps,
                Some(STEP_INSTALLED_APP),
                STATUS_FAILED,
                Some(code),
                true,
                Some(STEP_TRANSPORT),
            )
        }
    }
}

/// Keep the final report and the live journal in the same order.
pub(crate) struct Steps<'a> {
    values: Vec<Value>,
    notify: &'a mut dyn FnMut(&Value),
}
impl<'a> Steps<'a> {
    pub(crate) fn new(notify: &'a mut dyn FnMut(&Value)) -> Self {
        Self {
            values: Vec::new(),
            notify,
        }
    }
    pub(crate) fn push(&mut self, step: Value) {
        (self.notify)(&step);
        self.values.push(step);
    }
}
impl std::ops::Deref for Steps<'_> {
    type Target = [Value];
    fn deref(&self) -> &[Value] {
        &self.values
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

    fn png(width: u32, height: u32) -> Vec<u8> {
        let frame = image::RgbaImage::from_pixel(width, height, image::Rgba([255, 0, 0, 255]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(frame)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    fn oversized_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = PNG_SIGNATURE.to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes
    }

    struct FakeProbe {
        transport: Result<Vec<u8>, &'static str>,
        version: Result<Vec<u8>, &'static str>,
        battery: Result<Vec<u8>, &'static str>,
        frame: Result<Vec<u8>, &'static str>,
        installed: Result<Vec<u8>, &'static str>,
        calls: Vec<String>,
    }

    impl FakeProbe {
        fn new() -> Self {
            Self {
                transport: Ok(Vec::new()),
                version: Ok(b"14.0.1\n".to_vec()),
                battery: Ok(b"level: 85\n".to_vec()),
                frame: Ok(png(32, 48)),
                installed: Ok(b"package:com.example.app\n".to_vec()),
                calls: Vec::new(),
            }
        }

        fn probe(&mut self, key: &str) -> Result<Vec<u8>, &'static str> {
            self.calls.push(key.to_string());
            if key == PROBE_TRANSPORT {
                self.transport.clone()
            } else if key == PROBE_ANDROID_VERSION {
                self.version.clone()
            } else if key == PROBE_BATTERY {
                self.battery.clone()
            } else if key == PROBE_FRAME {
                self.frame.clone()
            } else if key == PROBE_INSTALLED_APP {
                self.installed.clone()
            } else {
                Err(PROBE_FAILED)
            }
        }
    }

    fn execute(scenario: &str, params: Value, probe: &mut FakeProbe) -> Value {
        run(
            scenario,
            "dev_001",
            &params,
            |key| probe.probe(key),
            || false,
        )
    }

    fn execute_cancelling(
        scenario: &str,
        params: Value,
        probe: &mut FakeProbe,
        cancel_after: usize,
    ) -> Value {
        let checks = Cell::new(0usize);
        run(
            scenario,
            "dev_001",
            &params,
            |key| probe.probe(key),
            || {
                let seen = checks.get();
                checks.set(seen + 1);
                seen >= cancel_after
            },
        )
    }

    fn step_ids(value: &Value) -> Vec<&str> {
        value["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| step["id"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn readiness_success_matches_python_contract() {
        let mut probe = FakeProbe::new();
        let value = execute(READINESS, json!({ "min_battery": 20 }), &mut probe);

        assert_eq!(value["device_id"], "dev_001");
        assert_eq!(value["status"], STATUS_SUCCEEDED);
        assert_eq!(value["step"], STEP_CHECK_THRESHOLD);
        assert!(value["code"].is_null());
        assert_eq!(value["last_ok_step"], STEP_CHECK_THRESHOLD);
        assert_eq!(value["safe_retry"], true);
        assert_eq!(value["route"], "usb");
        assert_eq!(value["battery"], 85);
        assert_eq!(
            value["steps"],
            json!([
                { "id": "transport", "status": "succeeded" },
                { "id": "android_version", "status": "succeeded", "version": "14.0.1", "value": "14.0.1" },
                { "id": "battery", "status": "succeeded", "battery": 85, "level": 85, "value": 85 },
                { "id": "check_threshold", "status": "succeeded" }
            ])
        );
        assert_eq!(probe.calls, ["transport", "android_version", "battery"]);
    }

    #[test]
    fn readiness_low_battery_fails_at_threshold() {
        let mut probe = FakeProbe::new();
        probe.battery = Ok(b"level: 19\n".to_vec());
        let value = execute(READINESS, json!({ "min_battery": 20 }), &mut probe);

        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_CHECK_THRESHOLD);
        assert_eq!(value["code"], BATTERY_LOW);
        assert_eq!(value["last_ok_step"], STEP_BATTERY);
        assert_eq!(value["battery"], 19);
        assert_eq!(
            value["steps"].as_array().unwrap().last().unwrap(),
            &json!({
                "id": "check_threshold",
                "status": "failed",
            })
        );
    }

    #[test]
    fn readiness_transport_failure_maps_unknown_codes() {
        let mut probe = FakeProbe::new();
        probe.transport = Err(USB_DISCONNECTED);
        let value = execute(READINESS, json!({}), &mut probe);
        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_TRANSPORT);
        assert_eq!(value["code"], USB_DISCONNECTED);
        assert!(value["last_ok_step"].is_null());
        assert_eq!(step_ids(&value), ["transport"]);

        let mut probe = FakeProbe::new();
        probe.transport = Err("SOMETHING_ELSE");
        let value = execute(READINESS, json!({}), &mut probe);
        assert_eq!(value["code"], PROBE_FAILED);
        assert_eq!(value["safe_retry"], true);
    }

    #[test]
    fn readiness_session_change_is_not_safe_to_retry() {
        let mut probe = FakeProbe::new();
        probe.battery = Err(USB_SESSION_CHANGED);
        let value = execute(READINESS, json!({}), &mut probe);
        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["code"], USB_SESSION_CHANGED);
        assert_eq!(value["safe_retry"], false);
        assert_eq!(value["last_ok_step"], STEP_ANDROID_VERSION);
    }

    #[test]
    fn readiness_invalid_battery_output_is_probe_failed() {
        for raw in [
            b"level: 101\n".to_vec(),
            b"voltage: 5\n".to_vec(),
            b"level: 85x\n".to_vec(),
        ] {
            let mut probe = FakeProbe::new();
            probe.battery = Ok(raw);
            let value = execute(READINESS, json!({}), &mut probe);
            assert_eq!(value["status"], STATUS_FAILED);
            assert_eq!(value["step"], STEP_BATTERY);
            assert_eq!(value["code"], PROBE_FAILED);
            assert_eq!(value["last_ok_step"], STEP_ANDROID_VERSION);
        }
    }

    #[test]
    fn readiness_accepts_any_non_empty_version() {
        let mut probe = FakeProbe::new();
        probe.version = Ok(b"Android 14\n".to_vec());
        let value = execute(READINESS, json!({}), &mut probe);
        assert_eq!(value["status"], STATUS_SUCCEEDED);
        assert_eq!(value["steps"][1]["version"], "Android 14");
    }

    #[test]
    fn readiness_cancellation_points() {
        let mut probe = FakeProbe::new();
        let value = execute_cancelling(READINESS, json!({}), &mut probe, 0);
        assert_eq!(value["status"], STATUS_CANCELLED);
        assert_eq!(value["step"], STEP_TRANSPORT);
        assert!(value["code"].is_null());
        assert!(value["last_ok_step"].is_null());
        assert_eq!(value["steps"], json!([]));
        assert!(probe.calls.is_empty());

        let mut probe = FakeProbe::new();
        let value = execute_cancelling(READINESS, json!({}), &mut probe, 1);
        assert_eq!(value["status"], STATUS_CANCELLED);
        assert_eq!(value["step"], STEP_ANDROID_VERSION);
        assert_eq!(value["last_ok_step"], STEP_TRANSPORT);
        assert_eq!(step_ids(&value), ["transport"]);

        let mut probe = FakeProbe::new();
        let value = execute_cancelling(READINESS, json!({}), &mut probe, 2);
        assert_eq!(value["step"], STEP_BATTERY);
        assert_eq!(value["last_ok_step"], STEP_ANDROID_VERSION);

        let mut probe = FakeProbe::new();
        let value = execute_cancelling(READINESS, json!({}), &mut probe, 3);
        assert_eq!(value["step"], STEP_CHECK_THRESHOLD);
        assert_eq!(value["last_ok_step"], STEP_BATTERY);
        assert_eq!(value["battery"], 85);
        assert_eq!(
            step_ids(&value),
            ["transport", "android_version", "battery"]
        );
    }

    #[test]
    fn readiness_rejects_invalid_min_battery() {
        for params in [
            json!({ "min_battery": 101 }),
            json!({ "min_battery": -1 }),
            json!({ "min_battery": 50.5 }),
            json!({ "min_battery": "20" }),
            json!({ "min_battery": true }),
        ] {
            let mut probe = FakeProbe::new();
            let value = execute(READINESS, params, &mut probe);
            assert!(value["error"].is_string(), "{value}");
            assert!(probe.calls.is_empty());
        }
    }

    #[test]
    fn invalid_serial_and_scenario_are_errors() {
        let mut probe = FakeProbe::new();
        let value = run(
            READINESS,
            "  ",
            &json!({}),
            |key| probe.probe(key),
            || false,
        );
        assert!(value["error"].is_string());
        let value = execute("unknown", json!({}), &mut probe);
        assert!(value["error"].is_string());
        assert!(probe.calls.is_empty());
    }

    #[test]
    fn diagnostics_without_frame_stops_at_battery() {
        let mut probe = FakeProbe::new();
        let value = execute(USB_DIAGNOSTICS, json!({}), &mut probe);

        assert_eq!(value["status"], STATUS_SUCCEEDED);
        assert_eq!(value["step"], STEP_BATTERY);
        assert_eq!(value["last_ok_step"], STEP_BATTERY);
        assert!(value["code"].is_null());
        assert_eq!(value["battery"], 85);
        assert_eq!(
            step_ids(&value),
            ["transport", "android_version", "battery"]
        );
        assert!(!probe.calls.iter().any(|call| call == "frame"));
    }

    #[test]
    fn diagnostics_requires_numeric_version() {
        let mut probe = FakeProbe::new();
        probe.version = Ok(b"14\nRAW_ANDROID_OUTPUT\n".to_vec());
        let value = execute(USB_DIAGNOSTICS, json!({}), &mut probe);
        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_ANDROID_VERSION);
        assert_eq!(value["code"], PROBE_FAILED);
        assert_eq!(value["last_ok_step"], STEP_TRANSPORT);
        assert!(!value.to_string().contains("RAW_ANDROID_OUTPUT"));
    }

    #[test]
    fn diagnostics_frame_success_reports_dimensions() {
        let mut probe = FakeProbe::new();
        let value = execute(USB_DIAGNOSTICS, json!({ "check_frame": true }), &mut probe);
        assert_eq!(value["status"], STATUS_SUCCEEDED);
        assert_eq!(value["step"], STEP_FRAME);
        assert_eq!(value["last_ok_step"], STEP_FRAME);
        assert_eq!(
            value["steps"].as_array().unwrap().last().unwrap(),
            &json!({ "id": "frame", "status": "succeeded", "width": 32, "height": 48 })
        );
        assert_eq!(
            probe.calls,
            ["transport", "android_version", "battery", "frame"]
        );
    }

    #[test]
    fn diagnostics_invalid_frame_fails_at_frame() {
        for raw in [
            b"not a png".to_vec(),
            png(32, 48)[..40].to_vec(),
            oversized_header(6000, 4001),
            oversized_header(0, 10),
        ] {
            let mut probe = FakeProbe::new();
            probe.frame = Ok(raw);
            let value = execute(USB_DIAGNOSTICS, json!({ "check_frame": true }), &mut probe);
            assert_eq!(value["status"], STATUS_FAILED);
            assert_eq!(value["step"], STEP_FRAME);
            assert_eq!(value["code"], INVALID_FRAME);
            assert_eq!(value["last_ok_step"], STEP_BATTERY);
            assert_eq!(
                value["steps"].as_array().unwrap().last().unwrap(),
                &json!({ "id": "frame", "status": "failed" })
            );
        }
    }

    #[test]
    fn diagnostics_frame_probe_errors_keep_code() {
        let mut probe = FakeProbe::new();
        probe.frame = Err(TIMEOUT);
        let value = execute(USB_DIAGNOSTICS, json!({ "check_frame": true }), &mut probe);
        assert_eq!(value["code"], TIMEOUT);
        assert_eq!(value["last_ok_step"], STEP_BATTERY);
    }

    #[test]
    fn diagnostics_cancellation_before_and_after_frame() {
        let mut probe = FakeProbe::new();
        let value = execute_cancelling(
            USB_DIAGNOSTICS,
            json!({ "check_frame": true }),
            &mut probe,
            3,
        );
        assert_eq!(value["status"], STATUS_CANCELLED);
        assert_eq!(value["step"], STEP_FRAME);
        assert_eq!(value["last_ok_step"], STEP_BATTERY);
        assert_eq!(
            step_ids(&value),
            ["transport", "android_version", "battery"]
        );
        assert!(!probe.calls.iter().any(|call| call == "frame"));

        let mut probe = FakeProbe::new();
        let value = execute_cancelling(
            USB_DIAGNOSTICS,
            json!({ "check_frame": true }),
            &mut probe,
            4,
        );
        assert_eq!(value["status"], STATUS_CANCELLED);
        assert_eq!(value["step"], STEP_FRAME);
        assert_eq!(
            step_ids(&value),
            ["transport", "android_version", "battery"]
        );
        assert!(probe.calls.iter().any(|call| call == "frame"));
    }

    #[test]
    fn diagnostics_transport_failure_during_cancel_is_cancelled() {
        let mut probe = FakeProbe::new();
        probe.transport = Err(USB_DISCONNECTED);
        let checks = Cell::new(0usize);
        let value = run(
            USB_DIAGNOSTICS,
            "dev_001",
            &json!({}),
            |key| probe.probe(key),
            || {
                let seen = checks.get();
                checks.set(seen + 1);
                seen >= 1
            },
        );
        assert_eq!(value["status"], STATUS_CANCELLED);
        assert_eq!(value["step"], STEP_TRANSPORT);
        assert_eq!(value["steps"], json!([]));
        assert!(value["code"].is_null());

        // Readiness keeps the failure because it has a threshold.
        let mut probe = FakeProbe::new();
        probe.transport = Err(USB_DISCONNECTED);
        let checks = Cell::new(0usize);
        let value = run(
            READINESS,
            "dev_001",
            &json!({}),
            |key| probe.probe(key),
            || {
                let seen = checks.get();
                checks.set(seen + 1);
                seen >= 1
            },
        );
        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["code"], USB_DISCONNECTED);
    }

    #[test]
    fn package_check_success_and_default_package() {
        let mut probe = FakeProbe::new();
        probe.installed = Ok(b"package:com.android.settings\n".to_vec());
        let value = execute(PACKAGE_CHECK, json!({}), &mut probe);

        assert_eq!(value["device_id"], "dev_001");
        assert_eq!(value["status"], STATUS_SUCCEEDED);
        assert_eq!(value["step"], STEP_INSTALLED_APP);
        assert!(value["code"].is_null());
        assert_eq!(value["last_ok_step"], STEP_INSTALLED_APP);
        assert_eq!(value["safe_retry"], true);
        assert_eq!(value["route"], "usb");
        assert_eq!(
            value["steps"],
            json!([
                { "id": "transport", "status": "succeeded" },
                { "id": "installed_app", "status": "succeeded" }
            ])
        );
    }

    #[test]
    fn package_check_requires_exact_package_line() {
        let mut probe = FakeProbe::new();
        probe.installed = Ok(b"package:com.example.app.extra\n".to_vec());
        let value = execute(
            PACKAGE_CHECK,
            json!({ "package": "com.example.app" }),
            &mut probe,
        );
        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_INSTALLED_APP);
        assert_eq!(value["code"], APP_NOT_INSTALLED);
        assert_eq!(value["last_ok_step"], STEP_TRANSPORT);
        assert_eq!(
            value["steps"].as_array().unwrap().last().unwrap(),
            &json!({ "id": "installed_app", "status": "failed", "code": APP_NOT_INSTALLED })
        );
    }

    #[test]
    fn package_check_rejects_malformed_output_and_package() {
        let mut probe = FakeProbe::new();
        probe.installed = Ok(b"RAW_PM_OUTPUT\n".to_vec());
        let value = execute(
            PACKAGE_CHECK,
            json!({ "package": "com.example.app" }),
            &mut probe,
        );
        assert_eq!(value["code"], PROBE_FAILED);

        let mut probe = FakeProbe::new();
        let value = execute(
            PACKAGE_CHECK,
            json!({ "package": "not a package" }),
            &mut probe,
        );
        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_INSTALLED_APP);
        assert_eq!(value["code"], PROBE_FAILED);
        assert_eq!(value["last_ok_step"], STEP_TRANSPORT);
        assert!(!probe.calls.iter().any(|call| call == "installed_app"));
    }

    #[test]
    fn package_check_transport_failure_shape() {
        let mut probe = FakeProbe::new();
        probe.transport = Err(USB_SESSION_CHANGED);
        let value = execute(PACKAGE_CHECK, json!({}), &mut probe);
        assert_eq!(value["status"], STATUS_FAILED);
        assert_eq!(value["step"], STEP_TRANSPORT);
        assert_eq!(value["code"], USB_SESSION_CHANGED);
        assert_eq!(value["safe_retry"], false);
        assert!(value.get("last_ok_step").is_none());
        assert_eq!(
            value["steps"],
            json!([{ "id": "transport", "status": "failed", "code": USB_SESSION_CHANGED }])
        );
        assert!(!probe.calls.iter().any(|call| call == "installed_app"));
    }

    #[test]
    fn package_check_cancellation_points() {
        let mut probe = FakeProbe::new();
        let value = execute_cancelling(PACKAGE_CHECK, json!({}), &mut probe, 0);
        assert_eq!(value["status"], STATUS_CANCELLED);
        assert!(value.get("step").is_none());
        assert!(value.get("code").is_none());
        assert!(value.get("last_ok_step").is_none());
        assert_eq!(value["steps"], json!([]));
        assert!(probe.calls.is_empty());

        let mut probe = FakeProbe::new();
        let value = execute_cancelling(PACKAGE_CHECK, json!({}), &mut probe, 1);
        assert_eq!(value["status"], STATUS_CANCELLED);
        assert_eq!(value["step"], STEP_INSTALLED_APP);
        assert!(value["code"].is_null());
        assert_eq!(value["last_ok_step"], STEP_TRANSPORT);
        assert_eq!(step_ids(&value), ["transport"]);
        assert!(!probe.calls.iter().any(|call| call == "installed_app"));
    }

    #[test]
    fn battery_parser_matches_python_regex() {
        assert_eq!(parse_battery_level(b"  level: 7\t\r\n"), Some(7));
        assert_eq!(parse_battery_level(b"level:0\n"), Some(0));
        assert_eq!(parse_battery_level(b"level: 100\n"), Some(100));
        assert_eq!(parse_battery_level(b"level: 101\n"), None);
        assert_eq!(parse_battery_level(b"voltage: 5\n"), None);
        assert_eq!(parse_battery_level(b"level: 7x\n"), None);
        assert_eq!(parse_battery_level(b"level: 1234\n"), None);
        assert_eq!(parse_battery_level(b"level: 7\nlevel: 9\n"), Some(7));
    }

    #[test]
    fn version_and_package_validators_match_python() {
        assert!(is_version_number("14"));
        assert!(is_version_number("14.0.1"));
        assert!(is_version_number("1.2.3.4"));
        assert!(!is_version_number("1.2.3.4.5"));
        assert!(!is_version_number("14\nRAW"));
        assert!(!is_version_number("v14"));
        assert!(!is_version_number(""));
        assert!(!is_version_number("1234"));

        assert!(is_android_package("com.example.app"));
        assert!(is_android_package("a.b"));
        assert!(is_android_package("_a.b"));
        assert!(!is_android_package("single"));
        assert!(!is_android_package(".a"));
        assert!(!is_android_package("a..b"));
        assert!(!is_android_package("not a package"));
    }

    #[test]
    fn png_dimensions_are_checked_before_decode() {
        assert_eq!(png_dimensions(&png(4, 6)), Some((4, 6)));
        assert_eq!(
            png_dimensions(&oversized_header(6000, 4000)),
            Some((6000, 4000))
        );
        assert_eq!(png_dimensions(&oversized_header(6000, 4001)), None);
        assert_eq!(png_dimensions(&oversized_header(0, 10)), None);
        assert_eq!(png_dimensions(b"not a png"), None);
        assert_eq!(frame_dimensions(&png(4, 6)), Some((4, 6)));
    }
}

#[test]
fn progress_arrives_before_next_probe_and_matches_the_report() {
    let events = std::cell::RefCell::new(Vec::new());
    let result = run_observed(
        "readiness",
        "A",
        &json!({}),
        |key| {
            let seen = events.borrow().len();
            match key {
                "transport" => {
                    assert_eq!(seen, 0);
                    Ok(vec![])
                }
                "android_version" => {
                    assert_eq!(seen, 1);
                    Ok(b"14".to_vec())
                }
                "battery" => {
                    assert_eq!(seen, 2);
                    Ok(b"level: 75".to_vec())
                }
                _ => panic!(),
            }
        },
        || false,
        &mut |event| events.borrow_mut().push(event.clone()),
    );
    assert_eq!(result["status"], "succeeded");
    assert_eq!(result["steps"], Value::Array(events.into_inner()));
}
