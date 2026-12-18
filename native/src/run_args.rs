//! Strict parsing for the read-only scenario CLI.
//!
//! Parsing performs no I/O. Versions and defaults come from the bundled
//! scenario catalog, only read-only scenarios are accepted, and every error
//! is a static Russian message without user-provided data.

use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::ffi::OsString;

const CATALOG: &str = include_str!("../scenarios.json");
const MAX_DEVICES: usize = 20;
const READ_ONLY: [&str; 5] = [
    "readiness",
    "usb_diagnostics",
    "phone_diagnostics",
    "full_diagnostics",
    "package_check",
];

const ERR_ARGS: &str = "Проверьте аргументы команды";
const ERR_OPERATION: &str = "Укажите операцию --plan, --start или --check";
const ERR_UTF8: &str = "Аргументы должны быть в кодировке UTF-8";
const ERR_DEVICE: &str = "Укажите от одного до двадцати уникальных устройств";
const ERR_SCENARIO: &str = "Выберите доступный сценарий только для чтения";
const ERR_PARAMS: &str = "Проверьте параметры сценария";
const ERR_FLAG: &str = "Неизвестный или повторный флаг";
const ERR_CONTROL: &str = "Проверка управления недоступна";
const ERR_TRANSPORT: &str = "Укажите ровно один --transport SERIAL=ID для каждого устройства";
const ERR_CONFIRM: &str = "Подтвердите точный набор устройств без повторов";
const ERR_REQUEST: &str = "Проверьте --request-id";
const ERR_CATALOG: &str = "Каталог сценариев недоступен";

/// Parse `--plan`, `--start`, or `--check` arguments into a run request.
///
/// `args[0]` is the operation. Device order is preserved. The function never
/// reads files, sockets, environment variables, or the clock.
pub fn parse(args: &[OsString]) -> Result<Value, &'static str> {
    let operation = args
        .first()
        .ok_or(ERR_OPERATION)?
        .to_str()
        .ok_or(ERR_UTF8)?;
    let plan = match operation {
        "--plan" => true,
        "--start" | "--check" => false,
        _ => return Err(ERR_OPERATION),
    };

    let mut devices = Vec::new();
    let mut transports = Vec::new();
    let mut confirm = None;
    let mut scenario = None;
    let mut min_battery = None;
    let mut check_frame = false;
    let mut package = None;
    let mut request_id = None;
    let mut snapshot_usb = false;

    let mut index = 1;
    while index < args.len() {
        let flag = args[index].to_str().ok_or(ERR_UTF8)?;
        match flag {
            "--device" => devices.push(next_value(args, &mut index)?.to_owned()),
            "--transport" if !plan => transports.push(next_value(args, &mut index)?.to_owned()),
            "--confirm" if !plan => {
                if confirm.is_some() {
                    return Err(ERR_FLAG);
                }
                let mut values = Vec::new();
                while let Some(next) = args.get(index + 1) {
                    let value = next.to_str().ok_or(ERR_UTF8)?;
                    if value.starts_with("--") {
                        break;
                    }
                    values.push(value.to_owned());
                    index += 1;
                }
                if values.is_empty() {
                    return Err(ERR_CONFIRM);
                }
                confirm = Some(values);
            }
            "--scenario" => {
                if scenario.is_some() {
                    return Err(ERR_FLAG);
                }
                scenario = Some(next_value(args, &mut index)?.to_owned());
            }
            "--min-battery" => {
                if min_battery.is_some() {
                    return Err(ERR_FLAG);
                }
                min_battery = Some(battery(next_value(args, &mut index)?)?);
            }
            "--check-frame" => {
                if check_frame {
                    return Err(ERR_FLAG);
                }
                check_frame = true;
            }
            "--package" => {
                if package.is_some() {
                    return Err(ERR_FLAG);
                }
                package = Some(next_value(args, &mut index)?.to_owned());
            }
            "--request-id" if !plan => {
                if request_id.is_some() {
                    return Err(ERR_FLAG);
                }
                let value = next_value(args, &mut index)?;
                if !valid_request_id(value) {
                    return Err(ERR_REQUEST);
                }
                request_id = Some(value.to_owned());
            }
            "--snapshot-usb" if plan => {
                if snapshot_usb {
                    return Err(ERR_FLAG);
                }
                snapshot_usb = true;
            }
            "--check-control" => return Err(ERR_CONTROL),
            _ => return Err(ERR_FLAG),
        }
        index += 1;
    }

    if !(1..=MAX_DEVICES).contains(&devices.len()) {
        return Err(ERR_DEVICE);
    }
    let mut unique = BTreeSet::new();
    for serial in &devices {
        if !crate::pilot_usb::local(serial) || !unique.insert(serial.as_str()) {
            return Err(ERR_DEVICE);
        }
    }

    let scenario = scenario.as_deref().unwrap_or("readiness");
    if !READ_ONLY.contains(&scenario) {
        return Err(ERR_SCENARIO);
    }
    let catalog: Value = serde_json::from_str(CATALOG).map_err(|_| ERR_CATALOG)?;
    let definition = catalog["scenarios"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["id"].as_str() == Some(scenario))
        })
        .ok_or(ERR_CATALOG)?;
    let version = definition["version"].as_str().ok_or(ERR_CATALOG)?;
    let mut params: Map<String, Value> = Map::new();
    for (name, field) in definition["parameters"].as_object().ok_or(ERR_CATALOG)? {
        params.insert(
            name.clone(),
            field.get("default").cloned().ok_or(ERR_CATALOG)?,
        );
    }

    if let Some(value) = min_battery {
        if !matches!(scenario, "readiness" | "full_diagnostics") {
            return Err(ERR_PARAMS);
        }
        params.insert("min_battery".to_owned(), serde_json::json!(value));
    }
    if check_frame {
        if scenario != "usb_diagnostics" {
            return Err(ERR_PARAMS);
        }
        params.insert("check_frame".to_owned(), serde_json::json!(true));
    }
    if let Some(value) = package {
        if scenario != "package_check" || !crate::usb::valid_package(&value) {
            return Err(ERR_PARAMS);
        }
        params.insert("package".to_owned(), serde_json::json!(value));
    }
    if scenario == "full_diagnostics" {
        params.insert("check_control".to_owned(), serde_json::json!(false));
    }

    let mut bindings: Map<String, Value> = Map::new();
    if !plan {
        let confirmed = confirm.ok_or(ERR_CONFIRM)?;
        if transports.len() != devices.len() {
            return Err(ERR_TRANSPORT);
        }
        let mut seen_serials = BTreeSet::new();
        let mut seen_ids = BTreeSet::new();
        for pair in &transports {
            let (serial, raw_id) = pair.rsplit_once('=').ok_or(ERR_TRANSPORT)?;
            if !devices.iter().any(|device| device.as_str() == serial)
                || !seen_serials.insert(serial)
            {
                return Err(ERR_TRANSPORT);
            }
            let id = transport_id(raw_id).ok_or(ERR_TRANSPORT)?;
            if !seen_ids.insert(id.clone()) {
                return Err(ERR_TRANSPORT);
            }
            bindings.insert(serial.to_owned(), serde_json::json!(id));
        }
        if bindings.len() != devices.len() {
            return Err(ERR_TRANSPORT);
        }

        if confirmed.len() != devices.len() {
            return Err(ERR_CONFIRM);
        }
        let mut confirmed_set = BTreeSet::new();
        for serial in &confirmed {
            if !confirmed_set.insert(serial.as_str()) {
                return Err(ERR_CONFIRM);
            }
        }
        if !devices
            .iter()
            .all(|serial| confirmed_set.contains(serial.as_str()))
        {
            return Err(ERR_CONFIRM);
        }
    }

    Ok(serde_json::json!({
        "scenario": scenario,
        "version": version,
        "params": Value::Object(params),
        "devices": devices,
        "bindings": Value::Object(bindings),
        "snapshot_usb": snapshot_usb,
        "request_id": request_id,
    }))
}

fn next_value<'a>(args: &'a [OsString], index: &mut usize) -> Result<&'a str, &'static str> {
    let next = args.get(*index + 1).ok_or(ERR_ARGS)?;
    let value = next.to_str().ok_or(ERR_UTF8)?;
    if value.starts_with("--") {
        return Err(ERR_ARGS);
    }
    *index += 1;
    Ok(value)
}

fn battery(raw: &str) -> Result<u64, &'static str> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ERR_PARAMS);
    }
    raw.parse::<u64>()
        .ok()
        .filter(|value| *value <= 100)
        .ok_or(ERR_PARAMS)
}

fn transport_id(raw: &str) -> Option<String> {
    let value = raw.parse::<u64>().ok()?;
    (value > 0 && value.to_string() == raw).then(|| raw.to_owned())
}

fn valid_request_id(id: &str) -> bool {
    (1..=96).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::parse;
    use serde_json::{json, Value};
    use std::ffi::OsString;

    fn run(args: &[&str]) -> Result<Value, &'static str> {
        let args: Vec<OsString> = args.iter().copied().map(OsString::from).collect();
        parse(&args)
    }

    fn run_owned(args: &[String]) -> Result<Value, &'static str> {
        let args: Vec<OsString> = args
            .iter()
            .map(|arg| OsString::from(arg.as_str()))
            .collect();
        parse(&args)
    }

    fn ok(args: &[&str]) -> Value {
        run(args).unwrap_or_else(|error| panic!("{error}: {args:?}"))
    }

    fn plan(scenario: &str, version: &str, params: Value) -> Value {
        json!({
            "scenario": scenario,
            "version": version,
            "params": params,
            "devices": ["A"],
            "bindings": {},
            "snapshot_usb": false,
            "request_id": null,
        })
    }

    #[test]
    fn plan_defaults_to_readiness_from_the_catalog() {
        assert_eq!(
            ok(&["--plan", "--device", "SERIAL1"]),
            json!({
                "scenario": "readiness",
                "version": "1.0.0",
                "params": {"min_battery": 20},
                "devices": ["SERIAL1"],
                "bindings": {},
                "snapshot_usb": false,
                "request_id": null,
            })
        );
    }

    #[test]
    fn plan_preserves_device_order_and_overrides_parameters() {
        let value = ok(&[
            "--plan",
            "--min-battery",
            "7",
            "--device",
            "B",
            "--device",
            "A",
        ]);
        assert_eq!(value["devices"], json!(["B", "A"]));
        assert_eq!(value["params"], json!({"min_battery": 7}));
        assert_eq!(value["scenario"], json!("readiness"));
        assert_eq!(value["version"], json!("1.0.0"));
    }

    #[test]
    fn plan_accepts_every_read_only_scenario() {
        assert_eq!(
            ok(&[
                "--plan",
                "--device",
                "A",
                "--scenario",
                "usb_diagnostics",
                "--check-frame",
            ]),
            plan("usb_diagnostics", "1.0.0", json!({"check_frame": true}))
        );
        assert_eq!(
            ok(&[
                "--plan",
                "--check-frame",
                "--device",
                "A",
                "--scenario",
                "usb_diagnostics",
            ]),
            plan("usb_diagnostics", "1.0.0", json!({"check_frame": true}))
        );
        assert_eq!(
            ok(&["--plan", "--device", "A", "--scenario", "phone_diagnostics"]),
            plan("phone_diagnostics", "1.0.0", json!({}))
        );
        assert_eq!(
            ok(&["--plan", "--device", "A", "--scenario", "full_diagnostics"]),
            plan(
                "full_diagnostics",
                "1.1.0",
                json!({"min_battery": 20, "check_control": false})
            )
        );
        assert_eq!(
            ok(&[
                "--plan",
                "--device",
                "A",
                "--scenario",
                "full_diagnostics",
                "--min-battery",
                "5",
            ]),
            plan(
                "full_diagnostics",
                "1.1.0",
                json!({"min_battery": 5, "check_control": false})
            )
        );
        assert_eq!(
            ok(&["--plan", "--device", "A", "--scenario", "package_check"]),
            plan(
                "package_check",
                "1.0.0",
                json!({"package": "com.android.settings"})
            )
        );
        assert_eq!(
            ok(&[
                "--plan",
                "--device",
                "A",
                "--scenario",
                "package_check",
                "--package",
                "com.example.demo",
            ]),
            plan(
                "package_check",
                "1.0.0",
                json!({"package": "com.example.demo"})
            )
        );
    }

    #[test]
    fn plan_can_request_a_usb_snapshot_without_bindings() {
        let value = ok(&["--plan", "--device", "A", "--snapshot-usb"]);
        assert_eq!(value["snapshot_usb"], json!(true));
        assert_eq!(value["bindings"], json!({}));
        assert_eq!(value["request_id"], Value::Null);
    }

    #[test]
    fn start_binds_each_device_exactly_once() {
        assert_eq!(
            ok(&[
                "--start",
                "--device",
                "SERIAL1",
                "--transport",
                "SERIAL1=7",
                "--confirm",
                "SERIAL1",
            ]),
            json!({
                "scenario": "readiness",
                "version": "1.0.0",
                "params": {"min_battery": 20},
                "devices": ["SERIAL1"],
                "bindings": {"SERIAL1": "7"},
                "snapshot_usb": false,
                "request_id": null,
            })
        );
    }

    #[test]
    fn check_accepts_two_devices_in_any_transport_order() {
        let value = ok(&[
            "--check",
            "--device",
            "B",
            "--device",
            "A",
            "--transport",
            "A=7",
            "--transport",
            "B=8",
            "--confirm",
            "B",
            "A",
            "--request-id",
            "a.b_c-D9",
        ]);
        assert_eq!(value["devices"], json!(["B", "A"]));
        assert_eq!(value["bindings"], json!({"A": "7", "B": "8"}));
        assert_eq!(value["request_id"], json!("a.b_c-D9"));
        assert_eq!(value["snapshot_usb"], json!(false));
    }

    #[test]
    fn request_id_is_limited_to_96_ascii_characters() {
        let accepted = "a".repeat(96);
        let value = ok(&[
            "--start",
            "--device",
            "A",
            "--transport",
            "A=7",
            "--confirm",
            "A",
            "--request-id",
            accepted.as_str(),
        ]);
        assert_eq!(value["request_id"], json!(accepted));

        let rejected = "a".repeat(97);
        for id in ["", rejected.as_str(), "a/b", "a b", "ид", "a!b"] {
            let result = run(&[
                "--start",
                "--device",
                "A",
                "--transport",
                "A=7",
                "--confirm",
                "A",
                "--request-id",
                id,
            ]);
            assert!(result.is_err(), "{id:?}");
        }
    }

    #[test]
    fn accepts_twenty_devices_and_rejects_twenty_one() {
        let mut args = vec!["--start".to_owned()];
        let mut devices = Vec::new();
        for i in 0..20 {
            let serial = format!("S{i:02}");
            args.push("--device".to_owned());
            args.push(serial.clone());
            devices.push(serial);
        }
        for i in 0..20 {
            args.push("--transport".to_owned());
            args.push(format!("S{i:02}={}", i + 1));
        }
        args.push("--confirm".to_owned());
        args.extend(devices.iter().cloned());
        let value = run_owned(&args).expect("twenty devices");
        assert_eq!(value["devices"], json!(devices));
        assert_eq!(value["bindings"].as_object().unwrap().len(), 20);
        assert_eq!(value["bindings"]["S00"], json!("1"));
        assert_eq!(value["bindings"]["S19"], json!("20"));

        let mut too_many = vec!["--plan".to_owned()];
        for i in 0..21 {
            too_many.push("--device".to_owned());
            too_many.push(format!("S{i:02}"));
        }
        assert!(run_owned(&too_many).is_err());
    }

    #[test]
    fn rejects_missing_operations_and_foreign_arguments() {
        let cases: Vec<Vec<&str>> = vec![
            vec![],
            vec!["--cancel"],
            vec!["--plan", "stray"],
            vec!["--plan", "--unknown"],
            vec!["--plan", "--device"],
            vec!["--plan", "--device", "--scenario", "readiness"],
            vec!["--plan", "--plan"],
            vec!["--start", "--plan"],
        ];
        for args in cases {
            assert!(run(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn rejects_invalid_or_duplicate_devices() {
        let long = "S".repeat(257);
        let cases: Vec<Vec<&str>> = vec![
            vec!["--plan"],
            vec!["--plan", "--device", ""],
            vec!["--plan", "--device", "SERIAL", "--device", "SERIAL"],
            vec!["--plan", "--device", " SERIAL"],
            vec!["--plan", "--device", "SERIAL "],
            vec!["--plan", "--device", "A:B"],
            vec!["--plan", "--device", "emulator-5554"],
            vec!["--plan", "--device", "A\tB"],
            vec!["--plan", "--device", long.as_str()],
        ];
        for args in cases {
            assert!(run(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn rejects_unknown_or_writable_scenarios() {
        for scenario in ["", "unknown", "settings_check", "phone_geo_setup"] {
            let result = run(&["--plan", "--device", "A", "--scenario", scenario]);
            assert!(result.is_err(), "{scenario}");
        }
    }

    #[test]
    fn rejects_parameters_outside_the_scenario_schema() {
        let cases: Vec<Vec<&str>> = vec![
            vec!["--plan", "--device", "A", "--min-battery", "101"],
            vec!["--plan", "--device", "A", "--min-battery", "255"],
            vec!["--plan", "--device", "A", "--min-battery", "-1"],
            vec!["--plan", "--device", "A", "--min-battery", "abc"],
            vec!["--plan", "--device", "A", "--min-battery", ""],
            vec![
                "--plan",
                "--device",
                "A",
                "--scenario",
                "usb_diagnostics",
                "--min-battery",
                "10",
            ],
            vec!["--plan", "--device", "A", "--check-frame"],
            vec![
                "--plan",
                "--device",
                "A",
                "--scenario",
                "readiness",
                "--check-frame",
            ],
            vec![
                "--plan",
                "--device",
                "A",
                "--scenario",
                "package_check",
                "--package",
                "com.x;echo",
            ],
            vec![
                "--plan",
                "--device",
                "A",
                "--scenario",
                "package_check",
                "--package",
                "",
            ],
            vec![
                "--plan",
                "--device",
                "A",
                "--scenario",
                "package_check",
                "--package",
                "nodot",
            ],
            vec!["--plan", "--device", "A", "--check-control"],
            vec![
                "--plan",
                "--device",
                "A",
                "--scenario",
                "full_diagnostics",
                "--check-control",
            ],
        ];
        for args in cases {
            assert!(run(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn rejects_repeated_flags() {
        let cases: Vec<Vec<&str>> = vec![
            vec![
                "--plan",
                "--device",
                "A",
                "--scenario",
                "readiness",
                "--scenario",
                "readiness",
            ],
            vec![
                "--plan",
                "--device",
                "A",
                "--min-battery",
                "1",
                "--min-battery",
                "2",
            ],
            vec![
                "--plan",
                "--device",
                "A",
                "--scenario",
                "usb_diagnostics",
                "--check-frame",
                "--check-frame",
            ],
            vec![
                "--plan",
                "--device",
                "A",
                "--scenario",
                "package_check",
                "--package",
                "a.b",
                "--package",
                "c.d",
            ],
            vec![
                "--plan",
                "--device",
                "A",
                "--snapshot-usb",
                "--snapshot-usb",
            ],
            vec![
                "--start",
                "--device",
                "A",
                "--transport",
                "A=7",
                "--confirm",
                "A",
                "--confirm",
                "A",
            ],
            vec![
                "--start",
                "--device",
                "A",
                "--transport",
                "A=7",
                "--confirm",
                "A",
                "--request-id",
                "a",
                "--request-id",
                "b",
            ],
        ];
        for args in cases {
            assert!(run(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn plan_rejects_start_only_flags() {
        for args in [
            vec!["--plan", "--device", "A", "--transport", "A=7"],
            vec!["--plan", "--device", "A", "--confirm", "A"],
            vec!["--plan", "--device", "A", "--request-id", "id"],
        ] {
            assert!(run(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn rejects_incomplete_or_conflicting_bindings() {
        let a = "PRIVATE_A";
        let b = "PRIVATE_B";
        let a7 = format!("{a}=7");
        let a8 = format!("{a}=8");
        let b7 = format!("{b}=7");
        let a0 = format!("{a}=0");
        let ax = format!("{a}=abc");
        let cases: Vec<Vec<&str>> = vec![
            vec!["--start", "--device", a],
            vec!["--start", "--device", a, "--transport", a7.as_str()],
            vec![
                "--start",
                "--device",
                a,
                "--transport",
                a7.as_str(),
                "--confirm",
                b,
            ],
            vec![
                "--start",
                "--device",
                a,
                "--transport",
                b7.as_str(),
                "--confirm",
                a,
            ],
            vec![
                "--start",
                "--device",
                a,
                "--device",
                b,
                "--transport",
                a7.as_str(),
                "--confirm",
                a,
                b,
            ],
            vec![
                "--start",
                "--device",
                a,
                "--device",
                b,
                "--transport",
                a7.as_str(),
                "--transport",
                b7.as_str(),
                "--confirm",
                a,
                b,
            ],
            vec![
                "--start",
                "--device",
                a,
                "--device",
                a,
                "--transport",
                a7.as_str(),
                "--transport",
                a8.as_str(),
                "--confirm",
                a,
                a,
            ],
            vec![
                "--start",
                "--device",
                a,
                "--transport",
                a0.as_str(),
                "--confirm",
                a,
            ],
            vec![
                "--start",
                "--device",
                a,
                "--transport",
                ax.as_str(),
                "--confirm",
                a,
            ],
            vec![
                "--start",
                "--device",
                a,
                "--transport",
                a7.as_str(),
                "--confirm",
                a,
                "--snapshot-usb",
            ],
            vec!["--check", "--device", a, "--transport", a7.as_str()],
            vec![
                "--check",
                "--device",
                a,
                "--transport",
                a7.as_str(),
                "--confirm",
                b,
            ],
        ];
        for args in cases {
            assert!(run(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn rejects_noncanonical_or_malformed_transports() {
        let a = "SERIAL";
        let pairs = [
            a.to_string(),
            format!("{a}=0"),
            format!("{a}=01"),
            format!("{a}=+7"),
            format!("{a}=-7"),
            format!("{a}= 7"),
            "=7".to_string(),
            format!("{a}=7=8"),
            format!("{a}=18446744073709551616"),
        ];
        for pair in &pairs {
            let result = run(&[
                "--start",
                "--device",
                a,
                "--transport",
                pair.as_str(),
                "--confirm",
                a,
            ]);
            assert!(result.is_err(), "{pair:?}");
        }
    }

    #[test]
    fn rejects_confirm_that_is_not_the_exact_device_set() {
        let a = "A";
        let b = "B";
        let cases: Vec<Vec<&str>> = vec![
            vec!["--start", "--device", a, "--transport", "A=7", "--confirm"],
            vec![
                "--start",
                "--device",
                a,
                "--transport",
                "A=7",
                "--confirm",
                a,
                a,
            ],
            vec![
                "--start",
                "--device",
                a,
                "--transport",
                "A=7",
                "--confirm",
                b,
            ],
            vec![
                "--start",
                "--device",
                a,
                "--device",
                b,
                "--transport",
                "A=7",
                "--transport",
                "B=8",
                "--confirm",
                a,
            ],
            vec![
                "--start",
                "--device",
                a,
                "--device",
                b,
                "--transport",
                "A=7",
                "--transport",
                "B=8",
                "--confirm",
                a,
                b,
                b,
            ],
            vec![
                "--start",
                "--device",
                a,
                "--transport",
                "A=7",
                "--confirm",
                "--request-id",
                "x",
            ],
        ];
        for args in cases {
            assert!(run(&args).is_err(), "{args:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_invalid_utf8_in_every_position() {
        use std::os::unix::ffi::OsStringExt;

        let bad = OsString::from_vec(vec![0xff, 0xfe]);
        let cases: Vec<Vec<OsString>> = vec![
            vec![bad.clone()],
            vec![
                OsString::from("--plan"),
                OsString::from("--device"),
                bad.clone(),
            ],
            vec![
                OsString::from("--plan"),
                OsString::from("--scenario"),
                bad.clone(),
                OsString::from("--device"),
                OsString::from("A"),
            ],
            vec![
                OsString::from("--start"),
                OsString::from("--device"),
                OsString::from("A"),
                OsString::from("--transport"),
                OsString::from("A=7"),
                OsString::from("--confirm"),
                bad,
            ],
        ];
        for args in cases {
            assert!(parse(&args).is_err(), "{args:?}");
        }
    }
}
