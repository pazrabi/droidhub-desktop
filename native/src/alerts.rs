//! Pure Watchdog alert escalation, a port of the `_CRITICAL` subset of
//! `desktop/autonomy.py` (the `_tick` alert block, lines 178-198).
//!
//! `advance` takes one Watchdog snapshot in the shape produced by
//! `watchdog::check`, compares it with the previous alert state and reports
//! whether a notification has to be delivered. It performs no I/O:
//! there is no Telegram client, no file, no clock and no global state. The
//! caller owns the state object and decides what to do with the returned
//! status and message.
//!
//! Semantics copied from the Python scheduler:
//!
//! * An incident is identified by `"<index>/<code>"` for a device (1-based
//!   position from the snapshot, never a serial) or `"watchdog/<code>"` for a
//!   fleet/Hub condition. Only the six `_CRITICAL` codes escalate; every
//!   other code is observed and ignored here.
//! * `USB_FLEET_DISCONNECTED` is added for the Hub scope when the snapshot
//!   lists at least one device and every listed device reports
//!   `USB_DISCONNECTED`, exactly like `if issues and all(...)` in Python.
//! * `sent` is intersected with the current critical incidents on every call,
//!   so a recovered incident is forgotten and will be reported again if it
//!   reappears. Incidents that are still active stay silent.
//! * A notification is attempted only when something new is pending and
//!   `now >= next_alert_attempt`. An attempt always pushes
//!   `next_alert_attempt` to `now + 60`, including a failed delivery, so a
//!   broken Telegram destination cannot turn into a tight retry loop.
//! * The message is exactly `"Watchdog\n"` followed by the unique pending
//!   codes, sorted lexicographically and joined with `\n`: no index, no
//!   serial, no trailing newline. On success every active critical incident
//!   is marked as sent; on failure `sent` is left untouched.
//!
//! The returned status is one of `"idle"` (nothing new), `"cooldown"`
//! (something new, but the 60 s pause is still running), `"sent"` (the
//! callback accepted the message) or `"failed"` (the callback rejected it).
//!
//! Malformed input never panics: a device without a positive integer `index`
//! or without an `issues` array is skipped, non-string issue codes are
//! ignored, and a `previous` value that is neither `null` nor an object is
//! treated as a fresh state. Unknown keys in `previous` are preserved, so the
//! caller may keep `alerts`, `jobs` and other fields in the same object.

use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

#[cfg(test)]
use crate::watchdog::ADB_UNAVAILABLE;
use crate::watchdog::{
    ADB_UNAUTHORIZED, BATTERY_OVERHEAT, INPUT_JOURNAL_UNAVAILABLE, INPUT_RECONCILE,
    USB_DISCONNECTED,
};
const HUB_UNAVAILABLE: &str = "HUB_UNAVAILABLE";
const USB_FLEET_DISCONNECTED: &str = "USB_FLEET_DISCONNECTED";

/// The only codes that trigger a notification, matching `_CRITICAL`.
const CRITICAL: [&str; 6] = [
    INPUT_RECONCILE,
    INPUT_JOURNAL_UNAVAILABLE,
    ADB_UNAUTHORIZED,
    HUB_UNAVAILABLE,
    USB_FLEET_DISCONNECTED,
    BATTERY_OVERHEAT,
];

/// Pause after every attempt, successful or not.
const COOLDOWN_SECONDS: i64 = 60;

const IDLE: &str = "idle";
const COOLDOWN: &str = "cooldown";
const SENT: &str = "sent";
const FAILED: &str = "failed";

/// Advance the alert state by one snapshot.
///
/// `previous` is `null` or the object returned by the previous call (extra
/// keys are kept as-is). `health` is the `watchdog::check` report: `devices`
/// is an array of objects with a 1-based `index` and an `issues` array.
/// `hub_failed` adds `watchdog/HUB_UNAVAILABLE`; the fleet condition is
/// derived from `health` alone. `now` is a Unix timestamp in seconds.
///
/// `send` is called at most once per call, only with a ready-to-deliver
/// message, and returns whether delivery succeeded. Nothing is retried here:
/// a `false` result is reported as `"failed"` and the caller retries on a
/// later tick after the 60 s pause.
///
/// Returns the updated state object (`sent` sorted array of incident keys and
/// `next_alert_attempt` in seconds) and the status described in the module
/// documentation.
pub(crate) fn advance(
    previous: &Value,
    health: &Value,
    hub_failed: bool,
    now: i64,
    mut send: impl FnMut(&str) -> bool,
) -> (Value, &'static str) {
    let mut state = match previous {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };

    let active = active_incidents(health, hub_failed);
    let already_sent: BTreeSet<String> = state
        .get("sent")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|key| active.contains(*key))
        .map(str::to_owned)
        .collect();
    let next_attempt = state
        .get("next_alert_attempt")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    let pending: Vec<&String> = active
        .iter()
        .filter(|key| !already_sent.contains(key.as_str()))
        .collect();
    let mut sent = already_sent;
    let mut next = next_attempt;

    let status = if pending.is_empty() {
        IDLE
    } else if now < next_attempt {
        COOLDOWN
    } else {
        // The pause is armed before delivery so a failing destination cannot
        // spin, exactly like the Python scheduler.
        next = now.saturating_add(COOLDOWN_SECONDS);
        let codes: BTreeSet<&str> = pending
            .iter()
            .map(|key| incident_code(key.as_str()))
            .collect();
        let message = format!(
            "Watchdog\n{}",
            codes.into_iter().collect::<Vec<_>>().join("\n")
        );
        if send(&message) {
            sent = active.clone();
            SENT
        } else {
            FAILED
        }
    };

    state.insert(
        "sent".to_owned(),
        json!(sent.iter().collect::<Vec<&String>>()),
    );
    state.insert("next_alert_attempt".to_owned(), json!(next));
    (Value::Object(state), status)
}

/// Every active critical incident of one snapshot.
///
/// The fleet code is computed from the raw device list, before any malformed
/// entry is skipped, so an unreadable snapshot can never fake a fleet outage:
/// a device without an `issues` array breaks the "all disconnected" condition.
fn active_incidents(health: &Value, hub_failed: bool) -> BTreeSet<String> {
    let mut active = BTreeSet::new();
    if let Some(devices) = health.get("devices").and_then(Value::as_array) {
        for device in devices {
            let Some(index) = device
                .get("index")
                .and_then(Value::as_i64)
                .filter(|index| *index >= 1)
            else {
                continue;
            };
            let Some(issues) = device.get("issues").and_then(Value::as_array) else {
                continue;
            };
            for code in issues
                .iter()
                .filter_map(Value::as_str)
                .filter(|code| CRITICAL.contains(code))
            {
                active.insert(format!("{index}/{code}"));
            }
        }
    }
    if hub_failed {
        active.insert(format!("watchdog/{HUB_UNAVAILABLE}"));
    }
    if fleet_disconnected(health) {
        active.insert(format!("watchdog/{USB_FLEET_DISCONNECTED}"));
    }
    active
}

/// `issues and all('USB_DISCONNECTED' in codes ...)`, without a serial list.
fn fleet_disconnected(health: &Value) -> bool {
    health
        .get("devices")
        .and_then(Value::as_array)
        .is_some_and(|devices| {
            !devices.is_empty()
                && devices.iter().all(|device| {
                    device
                        .get("issues")
                        .and_then(Value::as_array)
                        .is_some_and(|issues| {
                            issues
                                .iter()
                                .any(|code| code.as_str() == Some(USB_DISCONNECTED))
                        })
                })
        })
}

/// `"1/BATTERY_OVERHEAT"` -> `"BATTERY_OVERHEAT"`; no key is echoed whole.
fn incident_code(key: &str) -> &str {
    key.rsplit_once('/').map_or(key, |(_, code)| code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(index: i64, issues: &[&str]) -> Value {
        json!({
            "index": index,
            "level": 80,
            "temperature_c": 30.0,
            "charging": false,
            "issues": issues,
        })
    }

    fn health(devices: Vec<Value>) -> Value {
        json!({"cancelled": false, "devices": devices})
    }

    fn run(
        previous: &Value,
        health: &Value,
        hub_failed: bool,
        now: i64,
        ok: bool,
    ) -> (Value, &'static str, Vec<String>) {
        let mut messages = Vec::new();
        let (state, status) = advance(previous, health, hub_failed, now, |message| {
            messages.push(message.to_owned());
            ok
        });
        (state, status, messages)
    }

    fn sent(state: &Value) -> Vec<String> {
        state["sent"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn null_previous_and_no_incidents_is_idle() {
        let (state, status, messages) = run(&Value::Null, &health(vec![]), false, 1_000, true);
        assert_eq!(status, IDLE);
        assert!(messages.is_empty());
        assert_eq!(state, json!({"sent": [], "next_alert_attempt": 0}));
    }

    #[test]
    fn all_six_critical_codes_are_sent_once_sorted_and_anonymous() {
        let snapshot = health(vec![
            device(
                1,
                &[INPUT_RECONCILE, INPUT_JOURNAL_UNAVAILABLE, USB_DISCONNECTED],
            ),
            device(2, &[ADB_UNAUTHORIZED, BATTERY_OVERHEAT, USB_DISCONNECTED]),
        ]);
        let (state, status, messages) = run(&Value::Null, &snapshot, true, 1_000, true);
        assert_eq!(status, SENT);
        assert_eq!(
            messages,
            vec!["Watchdog\nADB_UNAUTHORIZED\nBATTERY_OVERHEAT\nHUB_UNAVAILABLE\nINPUT_JOURNAL_UNAVAILABLE\nINPUT_RECONCILE\nUSB_FLEET_DISCONNECTED"
                .to_owned()]
        );
        assert_eq!(
            sent(&state),
            vec![
                "1/INPUT_JOURNAL_UNAVAILABLE",
                "1/INPUT_RECONCILE",
                "2/ADB_UNAUTHORIZED",
                "2/BATTERY_OVERHEAT",
                "watchdog/HUB_UNAVAILABLE",
                "watchdog/USB_FLEET_DISCONNECTED",
            ]
        );
        assert_eq!(state["next_alert_attempt"], 1_060);
        let message = &messages[0];
        assert!(!message.contains('/'));
        assert!(!message.contains("watchdog"));
        assert!(!message.contains("1"));
        assert_eq!(message.lines().count(), 7);
        assert!(message.starts_with("Watchdog\n"));
        assert!(!message.ends_with('\n'));
    }

    #[test]
    fn single_code_message_has_no_trailing_newline() {
        let (_, status, messages) = run(
            &Value::Null,
            &health(vec![device(1, &[BATTERY_OVERHEAT])]),
            false,
            0,
            true,
        );
        assert_eq!(status, SENT);
        assert_eq!(messages, vec!["Watchdog\nBATTERY_OVERHEAT".to_owned()]);
    }

    #[test]
    fn non_critical_and_unknown_codes_are_ignored() {
        let snapshot = health(vec![device(
            1,
            &[
                "BATTERY_LOW",
                "BATTERY_UNKNOWN",
                "NETWORK_UNAVAILABLE",
                "USB_SESSION_CHANGED",
                "ADB_UNAVAILABLE",
                "SOMETHING_NEW",
                "",
            ],
        )]);
        let (state, status, messages) = run(&Value::Null, &snapshot, false, 1_000, true);
        assert_eq!(status, IDLE);
        assert!(messages.is_empty());
        assert_eq!(sent(&state), Vec::<String>::new());
    }

    #[test]
    fn fleet_requires_at_least_one_device_and_all_disconnected() {
        let fleet = health(vec![
            device(1, &[USB_DISCONNECTED]),
            device(2, &[USB_DISCONNECTED, BATTERY_OVERHEAT]),
        ]);
        let (state, status, messages) = run(&Value::Null, &fleet, false, 0, true);
        assert_eq!(status, SENT);
        assert_eq!(
            messages,
            vec!["Watchdog\nBATTERY_OVERHEAT\nUSB_FLEET_DISCONNECTED".to_owned()]
        );
        assert!(sent(&state).contains(&"watchdog/USB_FLEET_DISCONNECTED".to_owned()));

        for snapshot in [
            health(vec![]),
            health(vec![device(1, &[USB_DISCONNECTED]), device(2, &[])]),
            health(vec![
                device(1, &[USB_DISCONNECTED]),
                device(2, &[ADB_UNAVAILABLE]),
            ]),
            health(vec![device(1, &[USB_DISCONNECTED]), json!(5)]),
            health(vec![device(1, &[USB_DISCONNECTED]), json!({"index": 2})]),
            json!({"devices": "no"}),
            Value::Null,
        ] {
            let (state, status, messages) = run(&Value::Null, &snapshot, false, 0, true);
            assert_eq!(status, IDLE, "{snapshot}");
            assert!(messages.is_empty(), "{snapshot}");
            assert!(sent(&state).is_empty(), "{snapshot}");
        }
    }

    #[test]
    fn duplicate_codes_are_deduplicated_in_the_message_but_kept_per_incident() {
        let snapshot = health(vec![
            device(1, &[BATTERY_OVERHEAT]),
            device(2, &[BATTERY_OVERHEAT]),
        ]);
        let (state, status, messages) = run(&Value::Null, &snapshot, false, 0, true);
        assert_eq!(status, SENT);
        assert_eq!(messages, vec!["Watchdog\nBATTERY_OVERHEAT".to_owned()]);
        assert_eq!(
            sent(&state),
            vec!["1/BATTERY_OVERHEAT", "2/BATTERY_OVERHEAT"]
        );
    }

    #[test]
    fn already_sent_incidents_stay_silent() {
        let snapshot = health(vec![device(1, &[BATTERY_OVERHEAT])]);
        let previous = json!({
            "sent": ["1/BATTERY_OVERHEAT"],
            "next_alert_attempt": 9_999,
        });
        let (state, status, messages) = run(&previous, &snapshot, false, 10_000, true);
        assert_eq!(status, IDLE);
        assert!(messages.is_empty());
        assert_eq!(sent(&state), vec!["1/BATTERY_OVERHEAT"]);
        assert_eq!(state["next_alert_attempt"], 9_999);
    }

    #[test]
    fn recovery_clears_sent_and_is_not_reported() {
        let previous = json!({
            "sent": ["1/BATTERY_OVERHEAT", "watchdog/HUB_UNAVAILABLE"],
            "next_alert_attempt": 1_060,
        });
        let (state, status, messages) =
            run(&previous, &health(vec![device(1, &[])]), false, 2_000, true);
        assert_eq!(status, IDLE);
        assert!(messages.is_empty());
        assert_eq!(sent(&state), Vec::<String>::new());
        assert_eq!(state["next_alert_attempt"], 1_060);
    }

    #[test]
    fn partial_recovery_keeps_only_still_active_incidents() {
        let snapshot = health(vec![device(1, &[]), device(2, &[BATTERY_OVERHEAT])]);
        let previous = json!({
            "sent": ["1/BATTERY_OVERHEAT", "2/BATTERY_OVERHEAT"],
            "next_alert_attempt": 0,
        });
        let (state, status, messages) = run(&previous, &snapshot, false, 500, true);
        assert_eq!(status, IDLE);
        assert!(messages.is_empty());
        assert_eq!(sent(&state), vec!["2/BATTERY_OVERHEAT"]);
    }

    #[test]
    fn recovered_incident_is_reported_again_when_it_reappears() {
        let snapshot = health(vec![device(1, &[BATTERY_OVERHEAT])]);
        let previous = json!({"sent": [], "next_alert_attempt": 1_000});
        let (state, status, messages) = run(&previous, &snapshot, false, 1_000, true);
        assert_eq!(status, SENT);
        assert_eq!(messages, vec!["Watchdog\nBATTERY_OVERHEAT".to_owned()]);
        assert_eq!(sent(&state), vec!["1/BATTERY_OVERHEAT"]);
    }

    #[test]
    fn same_code_on_another_index_is_a_new_incident() {
        let snapshot = health(vec![device(2, &[BATTERY_OVERHEAT])]);
        let previous = json!({"sent": ["1/BATTERY_OVERHEAT"], "next_alert_attempt": 0});
        let (_, status, messages) = run(&previous, &snapshot, false, 100, true);
        assert_eq!(status, SENT);
        assert_eq!(messages, vec!["Watchdog\nBATTERY_OVERHEAT".to_owned()]);
    }

    #[test]
    fn cooldown_blocks_the_attempt_and_keeps_the_pause() {
        let snapshot = health(vec![device(1, &[BATTERY_OVERHEAT])]);
        let previous = json!({"sent": [], "next_alert_attempt": 1_060});
        for now in [1_000, 1_059] {
            let (state, status, messages) = run(&previous, &snapshot, false, now, true);
            assert_eq!(status, COOLDOWN);
            assert!(messages.is_empty());
            assert_eq!(state["next_alert_attempt"], 1_060);
            assert_eq!(sent(&state), Vec::<String>::new());
        }
        let (state, status, messages) = run(&previous, &snapshot, false, 1_060, true);
        assert_eq!(status, SENT);
        assert_eq!(messages, vec!["Watchdog\nBATTERY_OVERHEAT".to_owned()]);
        assert_eq!(state["next_alert_attempt"], 1_120);
    }

    #[test]
    fn failure_arms_the_same_pause_and_does_not_mark_sent() {
        let snapshot = health(vec![device(1, &[BATTERY_OVERHEAT])]);
        let (state, status, messages) = run(&Value::Null, &snapshot, false, 1_000, false);
        assert_eq!(status, FAILED);
        assert_eq!(messages.len(), 1);
        assert_eq!(state["next_alert_attempt"], 1_060);
        assert_eq!(sent(&state), Vec::<String>::new());

        let (_, status, messages) = run(&state, &snapshot, false, 1_059, true);
        assert_eq!(status, COOLDOWN);
        assert!(messages.is_empty());

        let (state, status, messages) = run(&state, &snapshot, false, 1_060, true);
        assert_eq!(status, SENT);
        assert_eq!(messages, vec!["Watchdog\nBATTERY_OVERHEAT".to_owned()]);
        assert_eq!(sent(&state), vec!["1/BATTERY_OVERHEAT"]);
        assert_eq!(state["next_alert_attempt"], 1_120);
    }

    #[test]
    fn success_marks_all_active_and_pauses_the_next_attempt() {
        let snapshot = health(vec![device(1, &[BATTERY_OVERHEAT, INPUT_RECONCILE])]);
        let (state, status, _) = run(&Value::Null, &snapshot, false, 1_000, true);
        assert_eq!(status, SENT);
        assert_eq!(
            sent(&state),
            vec!["1/BATTERY_OVERHEAT", "1/INPUT_RECONCILE"]
        );

        let later = health(vec![device(
            1,
            &[BATTERY_OVERHEAT, INPUT_RECONCILE, ADB_UNAUTHORIZED],
        )]);
        let (state, status, messages) = run(&state, &later, false, 1_030, true);
        assert_eq!(status, COOLDOWN);
        assert!(messages.is_empty());

        let (state, status, messages) = run(&state, &later, false, 1_060, true);
        assert_eq!(status, SENT);
        assert_eq!(messages, vec!["Watchdog\nADB_UNAUTHORIZED".to_owned()]);
        assert_eq!(
            sent(&state),
            vec![
                "1/ADB_UNAUTHORIZED",
                "1/BATTERY_OVERHEAT",
                "1/INPUT_RECONCILE",
            ]
        );
    }

    #[test]
    fn recovered_entries_are_dropped_from_sent_even_if_non_critical() {
        let previous = json!({
            "sent": ["1/BATTERY_LOW", "1/BATTERY_OVERHEAT", "SOMETHING"],
            "next_alert_attempt": 0,
        });
        let snapshot = health(vec![device(1, &[BATTERY_OVERHEAT])]);
        let (state, status, messages) = run(&previous, &snapshot, false, 0, true);
        assert_eq!(status, IDLE);
        assert!(messages.is_empty());
        assert_eq!(sent(&state), vec!["1/BATTERY_OVERHEAT"]);
    }

    #[test]
    fn hub_failure_alone_is_critical() {
        let (state, status, messages) = run(&Value::Null, &health(vec![]), true, 0, true);
        assert_eq!(status, SENT);
        assert_eq!(messages, vec!["Watchdog\nHUB_UNAVAILABLE".to_owned()]);
        assert_eq!(sent(&state), vec!["watchdog/HUB_UNAVAILABLE"]);
    }

    #[test]
    fn device_index_is_used_verbatim_without_a_serial() {
        let snapshot = json!({"devices": [{"index": 12, "issues": [ADB_UNAUTHORIZED]}]});
        let (state, status, messages) = run(&Value::Null, &snapshot, false, 0, true);
        assert_eq!(status, SENT);
        assert_eq!(messages, vec!["Watchdog\nADB_UNAUTHORIZED".to_owned()]);
        assert_eq!(sent(&state), vec!["12/ADB_UNAUTHORIZED"]);
        assert!(!messages[0].contains("12"));
    }

    #[test]
    fn hub_and_device_codes_are_sorted_together() {
        let (_, status, messages) = run(
            &Value::Null,
            &health(vec![device(1, &[BATTERY_OVERHEAT])]),
            true,
            0,
            true,
        );
        assert_eq!(status, SENT);
        assert_eq!(
            messages,
            vec!["Watchdog\nBATTERY_OVERHEAT\nHUB_UNAVAILABLE".to_owned()]
        );
    }

    #[test]
    fn malformed_health_is_ignored_without_panicking() {
        for snapshot in [
            Value::Null,
            json!([]),
            json!({}),
            json!({"devices": 7}),
            json!({"devices": [null, "x", 1.5, [], {}]}),
            json!({"devices": [
                {"index": 0, "issues": [BATTERY_OVERHEAT]},
                {"index": -1, "issues": [BATTERY_OVERHEAT]},
                {"index": 1.5, "issues": [BATTERY_OVERHEAT]},
                {"index": "1", "issues": [BATTERY_OVERHEAT]},
                {"index": 1, "issues": "BATTERY_OVERHEAT"},
            ]}),
        ] {
            let (state, status, messages) = run(&Value::Null, &snapshot, false, 0, true);
            assert_eq!(status, IDLE, "{snapshot}");
            assert!(messages.is_empty(), "{snapshot}");
            assert_eq!(sent(&state), Vec::<String>::new(), "{snapshot}");
            assert_eq!(state["next_alert_attempt"], 0, "{snapshot}");
        }

        // Only the string elements of an otherwise noisy issues array count.
        let noisy = json!({"devices": [
            {"index": 1, "issues": [1, true, null, BATTERY_OVERHEAT, []]},
        ]});
        let (state, status, messages) = run(&Value::Null, &noisy, false, 0, true);
        assert_eq!(status, SENT);
        assert_eq!(messages, vec!["Watchdog\nBATTERY_OVERHEAT".to_owned()]);
        assert_eq!(sent(&state), vec!["1/BATTERY_OVERHEAT"]);
    }

    #[test]
    fn malformed_previous_is_treated_as_fresh_state() {
        let snapshot = health(vec![device(1, &[BATTERY_OVERHEAT])]);
        for previous in [
            json!([]),
            json!("sent"),
            json!(42),
            json!(true),
            json!({"sent": "1/BATTERY_OVERHEAT"}),
            json!({"sent": [1, null, "2/BATTERY_OVERHEAT"]}),
            json!({"next_alert_attempt": "soon"}),
            json!({"next_alert_attempt": 1.5}),
            json!({"next_alert_attempt": -5}),
        ] {
            let (state, status, messages) = run(&previous, &snapshot, false, 1_000, true);
            assert_eq!(status, SENT, "{previous}");
            assert_eq!(messages.len(), 1, "{previous}");
            assert_eq!(sent(&state), vec!["1/BATTERY_OVERHEAT"], "{previous}");
            assert_eq!(state["next_alert_attempt"], 1_060, "{previous}");
        }
    }

    #[test]
    fn foreign_state_keys_are_preserved() {
        let previous = json!({
            "alerts": ["1/BATTERY_OVERHEAT"],
            "jobs": {"job": {"done": true}},
            "checked_at": "2026-01-01T00:00:00+00:00",
            "sent": [],
            "next_alert_attempt": 0,
        });
        let snapshot = health(vec![device(1, &[BATTERY_OVERHEAT])]);
        let (state, status, _) = run(&previous, &snapshot, false, 100, true);
        assert_eq!(status, SENT);
        assert_eq!(state["alerts"], previous["alerts"]);
        assert_eq!(state["jobs"], previous["jobs"]);
        assert_eq!(state["checked_at"], previous["checked_at"]);
        assert_eq!(state["sent"], json!(["1/BATTERY_OVERHEAT"]));
        assert_eq!(state["next_alert_attempt"], 160);
        assert_eq!(state.as_object().unwrap().len(), 5);
    }

    #[test]
    fn negative_and_extreme_timestamps_do_not_overflow() {
        let snapshot = health(vec![device(1, &[BATTERY_OVERHEAT])]);

        // The Python default is 0, so a pre-epoch timestamp is in cooldown.
        let (state, status, messages) = run(&Value::Null, &snapshot, false, -100, true);
        assert_eq!(status, COOLDOWN);
        assert!(messages.is_empty());
        assert_eq!(state["next_alert_attempt"], 0);

        let (state, status, _) = run(&Value::Null, &snapshot, false, i64::MAX, true);
        assert_eq!(status, SENT);
        assert_eq!(state["next_alert_attempt"], i64::MAX);

        let previous = json!({"sent": [], "next_alert_attempt": i64::MAX});
        let (state, status, _) = run(&previous, &snapshot, false, i64::MIN, true);
        assert_eq!(status, COOLDOWN);
        assert_eq!(state["next_alert_attempt"], i64::MAX);
    }

    #[test]
    fn send_is_called_at_most_once_per_advance() {
        let mut calls = 0;
        let snapshot = health(vec![
            device(1, &[BATTERY_OVERHEAT]),
            device(2, &[ADB_UNAUTHORIZED]),
        ]);
        let (_, status) = advance(&Value::Null, &snapshot, true, 0, |_| {
            calls += 1;
            true
        });
        assert_eq!(status, SENT);
        assert_eq!(calls, 1);
    }
}
