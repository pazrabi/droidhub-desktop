//! Read-only USB diagnostics for long diagnostic runs.
//!
//! Missing targets have null transport and never receive a command.
use crate::diagnostics;
use crate::journal::Journal;
use crate::usb::{Device, Session};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const INVALID_SELECTION: &str = "INVALID_SELECTION";
pub const TARGET_NOT_READY: &str = "TARGET_NOT_READY";
pub const TRANSPORT_CONFLICT: &str = "TRANSPORT_CONFLICT";
pub const SESSION_FAILED: &str = "SESSION_FAILED";
pub const SCAN_FAILED: &str = "SCAN_FAILED";
pub const JOURNAL_FAILED: &str = "JOURNAL_FAILED";

const MAX_TARGETS: usize = 20;

/// Whether `serial` is a single, ready, USB-attached target.
///
/// Returns `Some(false)` only when there is no row for `serial`. Returns
/// `Some(true)` only for one ready row with a non-empty `usb` and a positive
/// `transport`. Everything else (conflicts, offline, unauthorized, network
/// transports, emulators) is ambiguous and returns `None`.
pub fn presence(rows: &[Value], serial: &str) -> Option<bool> {
    if !local(serial) {
        return None;
    }
    let mut matches = rows.iter().filter(|row| row["serial"] == serial);
    let Some(row) = matches.next() else {
        return Some(false);
    };
    if matches.next().is_some() {
        return None;
    }
    if row["status"] != "ready"
        || row["usb"].as_str().is_none_or(str::is_empty)
        || transport(row).is_none()
    {
        return None;
    }
    Some(true)
}

/// Validate an explicit selection and resolve each serial to its USB transport.
///
/// The selection must contain 1..=20 unique serials. Every target must be a
/// ready USB device and every transport must be unique. Nothing is repaired,
/// substituted, or silently dropped.
pub fn targets(
    rows: &[Value],
    serials: &[String],
) -> Result<BTreeMap<String, String>, &'static str> {
    validate_serials(serials)?;
    let mut result = BTreeMap::new();
    let mut transports = BTreeSet::new();
    for serial in serials {
        if presence(rows, serial) != Some(true) {
            return Err(TARGET_NOT_READY);
        }
        let row = rows
            .iter()
            .find(|row| row["serial"] == serial.as_str())
            .ok_or(TARGET_NOT_READY)?;
        let transport = transport(row).ok_or(TARGET_NOT_READY)?;
        if !transports.insert(transport.clone()) {
            return Err(TRANSPORT_CONFLICT);
        }
        result.insert(serial.to_string(), transport);
    }
    Ok(result)
}

pub fn local(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && !s.contains(':')
        && !s.to_ascii_lowercase().starts_with("emulator-")
        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}
fn validate_serials(serials: &[String]) -> Result<(), &'static str> {
    let mut seen = BTreeSet::new();
    if !(1..=MAX_TARGETS).contains(&serials.len())
        || serials.iter().any(|s| !local(s) || !seen.insert(s))
    {
        return Err(INVALID_SELECTION);
    }
    Ok(())
}
fn transport(row: &Value) -> Option<String> {
    valid_transport(row["transport"].as_str()?)
}
pub(crate) fn valid_transport(tid: &str) -> Option<String> {
    tid.parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == tid)
        .map(|_| tid.to_owned())
}
fn observed(rows: &[Value], serials: &[String]) -> Value {
    let mut bindings = json!({});
    for serial in serials {
        let tid = rows
            .iter()
            .find(|row| row["serial"] == serial.as_str())
            .filter(|_| presence(rows, serial) == Some(true))
            .and_then(transport);
        bindings[serial] = json!(tid);
    }
    bindings
}
pub fn diagnose(path: &Path, id: &str, serials: &[String]) -> Result<String, &'static str> {
    validate_serials(serials)?;
    let session = Session::open().map_err(|_| SESSION_FAILED)?;
    let rows = crate::scan(false).map_err(|_| SCAN_FAILED)?;
    record_observations(path, id, serials, &rows, |serial, tid, step, params| {
        session.check()?;
        let raw = Device::new(serial, tid).read(step, params)?;
        session.check()?;
        Ok(raw)
    })
}
fn record_observations(
    path: &Path,
    id: &str,
    serials: &[String],
    rows: &[Value],
    mut read: impl FnMut(&str, &str, &str, &Value) -> Result<Vec<u8>, &'static str>,
) -> Result<String, &'static str> {
    let bindings = observed(rows, serials);
    let params = json!({"check_frame":false});
    let journal = Journal::open(path).map_err(|_| JOURNAL_FAILED)?;
    journal
        .begin_observation(id, &bindings)
        .map_err(|_| JOURNAL_FAILED)?;
    let written = serials.iter().try_for_each(|serial| {
        let result = if let Some(bound) = bindings[serial].as_str() {
            diagnostics::run(
                diagnostics::USB_DIAGNOSTICS,
                serial,
                &params,
                |step| read(serial, bound, step, &params),
                || journal.cancelled(id).unwrap_or(true),
            )
        } else if presence(rows, serial) == Some(false) {
            failed(serial, diagnostics::USB_DISCONNECTED)
        } else {
            failed(serial, diagnostics::USB_SESSION_CHANGED)
        };
        journal.record(id, serial, &result)
    });
    let finished = journal.finish(id);
    written.and(finished).map_err(|_| JOURNAL_FAILED)
}

fn failed(serial: &str, code: &'static str) -> Value {
    json!({
        "device_id": serial,
        "status": diagnostics::STATUS_FAILED,
        "code": code,
        "safe_retry": false,
        "route": "usb",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(serial: &str, status: &str, usb: Option<&str>, transport: Option<&str>) -> Value {
        json!({
            "serial": serial,
            "state": if status == "ready" { "device" } else { status },
            "model": "Test",
            "usb": usb,
            "transport": transport,
            "status": status,
        })
    }

    #[test]
    fn unavailable_devices_never_receive_commands_and_reconnect_resolves_again() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("runs.sqlite3");
        let serials = vec!["A".into(), "B".into()];
        let mut rows = vec![row("A", "ready", Some("usb:1"), Some("4"))];
        let mut observed = vec![];
        for (i, want) in ["partial", "partial", "succeeded"].into_iter().enumerate() {
            let status = record_observations(
                &db,
                &format!("test-{i}"),
                &serials,
                &rows,
                |s, t, step, _| match step {
                    "transport" => {
                        observed.push((s.to_owned(), t.to_owned()));
                        Ok(vec![])
                    }
                    "android_version" => Ok(b"14".to_vec()),
                    "battery" => Ok(b"level: 75".to_vec()),
                    _ => panic!("unexpected probe"),
                },
            )
            .unwrap();
            assert_eq!(status, want);
            if i == 0 {
                rows.push(row("B", "conflict", Some("usb:1"), Some("5")));
            }
            if i == 1 {
                rows[1] = row("B", "ready", Some("usb:2"), Some("9"));
            }
        }
        assert_eq!(
            observed,
            vec![
                ("A".into(), "4".into()),
                ("A".into(), "4".into()),
                ("A".into(), "4".into()),
                ("B".into(), "9".into())
            ]
        );
        let db = crate::compare::closed_db(&db).unwrap();
        for (id, code) in [
            ("test-0", "USB_DISCONNECTED"),
            ("test-1", "USB_SESSION_CHANGED"),
        ] {
            let raw: String = db
                .query_row(
                    "SELECT result FROM run_targets WHERE run_id=?1 AND device_id='B'",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
            let result: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(result["code"], code);
            assert_eq!(result["safe_retry"], false);
        }
    }
    #[test]
    fn presence_reports_absence_and_unusable_rows() {
        assert_eq!(presence(&[], "A"), Some(false));
        let ready = row("A", "ready", Some("usb:1"), Some("7"));
        assert_eq!(presence(std::slice::from_ref(&ready), "A"), Some(true));
        assert_eq!(presence(&[ready], "B"), Some(false));
        for bad in [
            row("A", "offline", Some("usb:1"), Some("7")),
            row("A", "unauthorized", Some("usb:1"), Some("7")),
            row("A", "conflict", Some("usb:1"), Some("7")),
            row("A", "unsupported", Some("usb:1"), Some("7")),
            row("A", "ready", None, Some("7")),
            row("A", "ready", Some(""), Some("7")),
            row("A", "ready", Some("usb:1"), None),
            row("A", "ready", Some("usb:1"), Some("0")),
            row("A", "ready", Some("usb:1"), Some("abc")),
            row("A", "ready", Some("usb:1"), Some("07")),
        ] {
            assert_eq!(presence(&[bad], "A"), None);
        }
    }

    #[test]
    fn presence_rejects_conflicting_duplicate_serial() {
        let rows = vec![
            row("A", "ready", Some("usb:1"), Some("7")),
            row("A", "ready", Some("usb:2"), Some("8")),
        ];
        assert_eq!(presence(&rows, "A"), None);
    }

    #[test]
    fn targets_accepts_valid_unique_usb_selection() {
        let rows = vec![
            row("A", "ready", Some("usb:1"), Some("7")),
            row("B", "ready", Some("usb:2"), Some("8")),
            row("C", "offline", Some("usb:3"), Some("9")),
        ];
        let serials = vec!["B".to_string(), "A".to_string()];
        let map = targets(&rows, &serials).unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("A").map(String::as_str), Some("7"));
        assert_eq!(map.get("B").map(String::as_str), Some("8"));
        assert!(!map.contains_key("C"));
    }

    #[test]
    fn targets_rejects_duplicates_and_invalid_selections() {
        let rows = vec![
            row("A", "ready", Some("usb:1"), Some("7")),
            row("B", "ready", Some("usb:2"), Some("8")),
        ];
        assert_eq!(targets(&rows, &[]).unwrap_err(), INVALID_SELECTION);
        assert_eq!(
            targets(&rows, &["A".into(), "A".into()]).unwrap_err(),
            INVALID_SELECTION
        );
        let many: Vec<String> = (0..21).map(|index| format!("S{index}")).collect();
        assert_eq!(targets(&rows, &many).unwrap_err(), INVALID_SELECTION);
        assert_eq!(
            targets(&rows, &["A".into(), "Z".into()]).unwrap_err(),
            TARGET_NOT_READY
        );
        let with_offline = vec![
            row("A", "ready", Some("usb:1"), Some("9")),
            row("B", "offline", Some("usb:2"), Some("8")),
        ];
        assert_eq!(
            targets(&with_offline, &["A".into(), "B".into()]).unwrap_err(),
            TARGET_NOT_READY
        );
    }

    #[test]
    fn targets_rejects_duplicate_transports() {
        let rows = vec![
            row("A", "ready", Some("usb:1"), Some("7")),
            row("B", "ready", Some("usb:2"), Some("7")),
        ];
        assert_eq!(
            targets(&rows, &["A".into(), "B".into()]).unwrap_err(),
            TRANSPORT_CONFLICT
        );
    }

    #[test]
    fn unavailable_targets_have_no_transport_and_cannot_be_queued() {
        let rows = [
            row("A", "ready", Some("usb:1"), Some("7")),
            row("B", "offline", Some("usb:2"), Some("8")),
        ];
        let bindings = observed(&rows, &["A".into(), "B".into(), "C".into()]);
        assert_eq!(bindings, json!({"A":"7","B":null,"C":null}));
        let dir = tempfile::tempdir().unwrap();
        let db = Journal::open(&dir.path().join("runs.sqlite3")).unwrap();
        assert!(db
            .enqueue(
                "normal",
                &json!({"scenario":"usb_diagnostics","params":{},"bindings":bindings})
            )
            .is_err());
        db.begin_observation("pilot", &bindings).unwrap();
        assert!(db.managed_runs().unwrap().is_empty());
        assert_eq!(db.finish("pilot").unwrap(), "failed");
        for s in ["x:123", "emulator-10", "A B", ""] {
            assert_eq!(presence(&[], s), None);
        }
    }
}
