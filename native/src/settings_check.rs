//! Pure settings-check state machine. All I/O is supplied through callbacks.

use serde_json::{json, Value};

const ROUTE: &str = "usb";
const TRANSPORT: &str = "transport";
const CONTROL: &str = "control";
const CLAIM: &str = "claim";
const RECONCILE: &str = "reconcile";
const SCREEN: &str = "screen";
const INTENT: &str = "intent";
const OPEN: &str = "open";
const SETTINGS_RECONCILED: &str = "settings_reconciled";
const SETTINGS_SCREEN: &str = "settings_screen";
const SETTINGS_INTENT: &str = "settings_intent";
const SETTINGS_OPEN: &str = "settings_open";
const USB_SESSION_CHANGED: &str = "USB_SESSION_CHANGED";
const PENDING_SETTINGS: &str = "PENDING_SETTINGS";
const INPUT_OUTCOME_UNKNOWN: &str = "INPUT_OUTCOME_UNKNOWN";
const SETTINGS_VISIBLE: &str = "SETTINGS_VISIBLE";
const INPUT_NOT_SENT: &str = "INPUT_NOT_SENT";

fn record_step(steps: &mut Vec<Value>, id: &str, status: &str, code: Option<&str>) {
    let mut entry = json!({"id": id, "status": status});
    if let Some(code) = code {
        entry["code"] = json!(code);
    }
    steps.push(entry);
}

fn report(
    serial: &str,
    status: &str,
    step_id: &str,
    code: Option<&str>,
    safe_retry: bool,
    steps: Vec<Value>,
) -> Value {
    json!({
        "device_id": serial,
        "status": status,
        "step": step_id,
        "steps": steps,
        "code": code,
        "route": ROUTE,
        "safe_retry": safe_retry,
    })
}

/// Run the settings check using only the supplied action and cancellation hooks.
///
/// `action` receives one of `transport`, `claim`, `reconcile`, `screen`,
/// `intent`, or `open`. Claim may report `PENDING_SETTINGS` to request a
/// reconcile-only run; all other errors are terminal.
pub(crate) fn run(
    serial: &str,
    embedded: bool,
    mut action: impl FnMut(&str) -> Result<(), &'static str>,
    mut cancelled: impl FnMut() -> bool,
) -> Value {
    let mut steps = Vec::new();
    let transport_step = if embedded { CONTROL } else { TRANSPORT };

    if cancelled() {
        return report(serial, "cancelled", transport_step, None, true, steps);
    }
    if let Err(code) = action(TRANSPORT) {
        record_step(&mut steps, transport_step, "failed", Some(code));
        return report(
            serial,
            "failed",
            transport_step,
            Some(code),
            code != USB_SESSION_CHANGED,
            steps,
        );
    }
    if !embedded {
        record_step(&mut steps, TRANSPORT, "succeeded", None);
    }

    match action(CLAIM) {
        Ok(()) => {}
        Err(PENDING_SETTINGS) => {
            if cancelled() {
                return report(serial, "cancelled", SETTINGS_RECONCILED, None, false, steps);
            }
            return match action(RECONCILE) {
                Ok(()) => {
                    record_step(
                        &mut steps,
                        SETTINGS_RECONCILED,
                        "succeeded",
                        Some(SETTINGS_VISIBLE),
                    );
                    report(serial, "succeeded", SETTINGS_RECONCILED, None, true, steps)
                }
                Err(_) => {
                    record_step(
                        &mut steps,
                        SETTINGS_RECONCILED,
                        "failed",
                        Some(INPUT_OUTCOME_UNKNOWN),
                    );
                    report(
                        serial,
                        "failed",
                        SETTINGS_RECONCILED,
                        Some(INPUT_OUTCOME_UNKNOWN),
                        false,
                        steps,
                    )
                }
            };
        }
        Err(code) => {
            record_step(&mut steps, SETTINGS_OPEN, "failed", Some(code));
            return report(serial, "failed", SETTINGS_OPEN, Some(code), false, steps);
        }
    }

    if cancelled() {
        record_step(&mut steps, SETTINGS_OPEN, "skipped", Some(INPUT_NOT_SENT));
        return report(
            serial,
            "cancelled",
            SETTINGS_OPEN,
            Some(INPUT_NOT_SENT),
            true,
            steps,
        );
    }
    if let Err(code) = action(SCREEN) {
        record_step(&mut steps, SETTINGS_SCREEN, "failed", Some(code));
        return report(
            serial,
            "failed",
            SETTINGS_SCREEN,
            Some(code),
            code != USB_SESSION_CHANGED,
            steps,
        );
    }
    record_step(&mut steps, SETTINGS_SCREEN, "succeeded", None);

    if cancelled() {
        record_step(&mut steps, SETTINGS_OPEN, "skipped", Some(INPUT_NOT_SENT));
        return report(
            serial,
            "cancelled",
            SETTINGS_OPEN,
            Some(INPUT_NOT_SENT),
            true,
            steps,
        );
    }
    if let Err(code) = action(INTENT) {
        record_step(&mut steps, SETTINGS_INTENT, "failed", Some(code));
        return report(serial, "failed", SETTINGS_INTENT, Some(code), false, steps);
    }
    record_step(&mut steps, SETTINGS_INTENT, "succeeded", None);

    match action(OPEN) {
        Ok(()) => {
            record_step(
                &mut steps,
                SETTINGS_OPEN,
                "succeeded",
                Some(SETTINGS_VISIBLE),
            );
            report(serial, "succeeded", SETTINGS_OPEN, None, true, steps)
        }
        Err(_) => {
            record_step(
                &mut steps,
                SETTINGS_OPEN,
                "failed",
                Some(INPUT_OUTCOME_UNKNOWN),
            );
            report(
                serial,
                "failed",
                SETTINGS_OPEN,
                Some(INPUT_OUTCOME_UNKNOWN),
                false,
                steps,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn ok(_: &str) -> Result<(), &'static str> {
        Ok(())
    }

    fn never(_: &str) -> Result<(), &'static str> {
        panic!("unexpected action")
    }

    fn run_with<F, C>(
        embedded: bool,
        mut action: F,
        mut cancelled_at: C,
    ) -> (Value, Vec<String>, usize)
    where
        F: FnMut(&str) -> Result<(), &'static str>,
        C: FnMut(usize) -> bool,
    {
        let mut actions = Vec::new();
        let mut checks = 0;
        let result = run(
            "SERIAL",
            embedded,
            |name| {
                actions.push(name.to_owned());
                action(name)
            },
            || {
                checks += 1;
                cancelled_at(checks)
            },
        );
        (result, actions, checks)
    }

    fn names(actions: &[String]) -> Vec<&str> {
        actions.iter().map(String::as_str).collect()
    }

    #[test]
    fn new_command_verifies_transport_and_confirms_settings() {
        for embedded in [false, true] {
            let (result, actions, checks) = run_with(embedded, ok, |_| false);
            assert_eq!(
                names(&actions),
                vec!["transport", "claim", "screen", "intent", "open"]
            );
            assert_eq!(checks, 3);
            let steps = if embedded {
                json!([
                    {"id": "settings_screen", "status": "succeeded"},
                    {"id": "settings_intent", "status": "succeeded"},
                    {"id": "settings_open", "status": "succeeded", "code": "SETTINGS_VISIBLE"}
                ])
            } else {
                json!([
                    {"id": "transport", "status": "succeeded"},
                    {"id": "settings_screen", "status": "succeeded"},
                    {"id": "settings_intent", "status": "succeeded"},
                    {"id": "settings_open", "status": "succeeded", "code": "SETTINGS_VISIBLE"}
                ])
            };
            assert_eq!(
                result,
                json!({
                    "device_id": "SERIAL",
                    "status": "succeeded",
                    "step": "settings_open",
                    "steps": steps,
                    "code": null,
                    "route": "usb",
                    "safe_retry": true
                })
            );
        }
    }

    #[test]
    fn initial_cancellation_stops_before_transport() {
        for (embedded, stage) in [(false, "transport"), (true, "control")] {
            let (result, actions, checks) = run_with(embedded, never, |_| true);
            assert!(actions.is_empty());
            assert_eq!(checks, 1);
            assert_eq!(
                result,
                json!({
                    "device_id": "SERIAL",
                    "status": "cancelled",
                    "step": stage,
                    "steps": [],
                    "code": null,
                    "route": "usb",
                    "safe_retry": true
                })
            );
        }
    }

    #[test]
    fn transport_failures_record_stage_and_retry_safety() {
        for (embedded, stage) in [(false, "transport"), (true, "control")] {
            for (code, safe_retry) in [("PROBE_FAILED", true), ("USB_SESSION_CHANGED", false)] {
                let (result, actions, checks) = run_with(embedded, |_| Err(code), |_| false);
                assert_eq!(names(&actions), vec!["transport"]);
                assert_eq!(checks, 1);
                assert_eq!(result["status"], "failed");
                assert_eq!(result["step"], stage);
                assert_eq!(result["code"], code);
                assert_eq!(result["safe_retry"], safe_retry);
                assert_eq!(
                    result["steps"],
                    json!([{"id": stage, "status": "failed", "code": code}])
                );
            }
        }
    }

    #[test]
    fn claim_errors_stop_without_retries() {
        for embedded in [false, true] {
            for code in ["INPUT_BUSY_OR_PENDING", "INPUT_JOURNAL_FAILED"] {
                let (result, actions, checks) = run_with(
                    embedded,
                    |name| if name == "claim" { Err(code) } else { Ok(()) },
                    |_| false,
                );
                assert_eq!(names(&actions), vec!["transport", "claim"]);
                assert_eq!(checks, 1);
                assert_eq!(result["status"], "failed");
                assert_eq!(result["step"], "settings_open");
                assert_eq!(result["code"], code);
                assert_eq!(result["safe_retry"], false);
                let steps = if embedded {
                    json!([{"id": "settings_open", "status": "failed", "code": code}])
                } else {
                    json!([
                        {"id": "transport", "status": "succeeded"},
                        {"id": "settings_open", "status": "failed", "code": code}
                    ])
                };
                assert_eq!(result["steps"], steps);
            }
        }
    }

    #[test]
    fn pending_settings_cancels_before_reconcile_without_retry() {
        for embedded in [false, true] {
            let (result, actions, checks) = run_with(
                embedded,
                |name| {
                    if name == "claim" {
                        Err("PENDING_SETTINGS")
                    } else {
                        Ok(())
                    }
                },
                |call| call >= 2,
            );
            assert_eq!(names(&actions), vec!["transport", "claim"]);
            assert_eq!(checks, 2);
            assert_eq!(result["status"], "cancelled");
            assert_eq!(result["step"], "settings_reconciled");
            assert_eq!(result["code"], Value::Null);
            assert_eq!(result["safe_retry"], false);
            let steps = if embedded {
                json!([])
            } else {
                json!([{"id": "transport", "status": "succeeded"}])
            };
            assert_eq!(result["steps"], steps);
        }
    }

    #[test]
    fn pending_settings_reconciles_without_opening() {
        for embedded in [false, true] {
            let (result, actions, checks) = run_with(
                embedded,
                |name| {
                    if name == "claim" {
                        Err("PENDING_SETTINGS")
                    } else {
                        Ok(())
                    }
                },
                |_| false,
            );
            assert_eq!(names(&actions), vec!["transport", "claim", "reconcile"]);
            assert_eq!(checks, 2);
            assert_eq!(result["status"], "succeeded");
            assert_eq!(result["step"], "settings_reconciled");
            assert_eq!(result["code"], Value::Null);
            assert_eq!(result["safe_retry"], true);
            let steps = if embedded {
                json!([{
                    "id": "settings_reconciled",
                    "status": "succeeded",
                    "code": "SETTINGS_VISIBLE"
                }])
            } else {
                json!([
                    {"id": "transport", "status": "succeeded"},
                    {
                        "id": "settings_reconciled",
                        "status": "succeeded",
                        "code": "SETTINGS_VISIBLE"
                    }
                ])
            };
            assert_eq!(result["steps"], steps);
        }
    }

    #[test]
    fn reconcile_failure_is_always_unknown_and_not_retryable() {
        for error in [
            "INPUT_OUTCOME_UNKNOWN",
            "USB_SESSION_CHANGED",
            "PROBE_FAILED",
            "INPUT_JOURNAL_FAILED",
        ] {
            let (result, actions, checks) = run_with(
                false,
                |name| match name {
                    "claim" => Err("PENDING_SETTINGS"),
                    "reconcile" => Err(error),
                    _ => Ok(()),
                },
                |_| false,
            );
            assert_eq!(names(&actions), vec!["transport", "claim", "reconcile"]);
            assert_eq!(checks, 2);
            assert_eq!(result["status"], "failed");
            assert_eq!(result["step"], "settings_reconciled");
            assert_eq!(result["code"], "INPUT_OUTCOME_UNKNOWN");
            assert_eq!(result["safe_retry"], false);
            assert_eq!(
                result["steps"],
                json!([
                    {"id": "transport", "status": "succeeded"},
                    {
                        "id": "settings_reconciled",
                        "status": "failed",
                        "code": "INPUT_OUTCOME_UNKNOWN"
                    }
                ])
            );
        }
    }

    #[test]
    fn cancellation_after_claim_skips_before_screen() {
        for embedded in [false, true] {
            let (result, actions, checks) = run_with(
                embedded,
                |name| {
                    if name == "transport" || name == "claim" {
                        Ok(())
                    } else {
                        panic!("unexpected action {name}")
                    }
                },
                |call| call >= 2,
            );
            assert_eq!(names(&actions), vec!["transport", "claim"]);
            assert_eq!(checks, 2);
            assert_eq!(result["status"], "cancelled");
            assert_eq!(result["step"], "settings_open");
            assert_eq!(result["code"], "INPUT_NOT_SENT");
            assert_eq!(result["safe_retry"], true);
            let steps = if embedded {
                json!([{
                    "id": "settings_open",
                    "status": "skipped",
                    "code": "INPUT_NOT_SENT"
                }])
            } else {
                json!([
                    {"id": "transport", "status": "succeeded"},
                    {
                        "id": "settings_open",
                        "status": "skipped",
                        "code": "INPUT_NOT_SENT"
                    }
                ])
            };
            assert_eq!(result["steps"], steps);
        }
    }

    #[test]
    fn screen_failures_record_stage_and_retry_safety() {
        for (error, safe_retry) in [
            ("SCREEN_ASLEEP", true),
            ("PROBE_FAILED", true),
            ("USB_SESSION_CHANGED", false),
        ] {
            let (result, actions, checks) = run_with(
                false,
                |name| if name == "screen" { Err(error) } else { Ok(()) },
                |_| false,
            );
            assert_eq!(names(&actions), vec!["transport", "claim", "screen"]);
            assert_eq!(checks, 2);
            assert_eq!(result["status"], "failed");
            assert_eq!(result["step"], "settings_screen");
            assert_eq!(result["code"], error);
            assert_eq!(result["safe_retry"], safe_retry);
            assert_eq!(
                result["steps"],
                json!([
                    {"id": "transport", "status": "succeeded"},
                    {"id": "settings_screen", "status": "failed", "code": error}
                ])
            );
        }
    }

    #[test]
    fn cancellation_after_screen_skips_before_intent() {
        for embedded in [false, true] {
            let (result, actions, checks) = run_with(
                embedded,
                |name| {
                    if name == "transport" || name == "claim" || name == "screen" {
                        Ok(())
                    } else {
                        panic!("unexpected action {name}")
                    }
                },
                |call| call >= 3,
            );
            assert_eq!(names(&actions), vec!["transport", "claim", "screen"]);
            assert_eq!(checks, 3);
            assert_eq!(result["status"], "cancelled");
            assert_eq!(result["step"], "settings_open");
            assert_eq!(result["code"], "INPUT_NOT_SENT");
            assert_eq!(result["safe_retry"], true);
            let steps = if embedded {
                json!([
                    {"id": "settings_screen", "status": "succeeded"},
                    {
                        "id": "settings_open",
                        "status": "skipped",
                        "code": "INPUT_NOT_SENT"
                    }
                ])
            } else {
                json!([
                    {"id": "transport", "status": "succeeded"},
                    {"id": "settings_screen", "status": "succeeded"},
                    {
                        "id": "settings_open",
                        "status": "skipped",
                        "code": "INPUT_NOT_SENT"
                    }
                ])
            };
            assert_eq!(result["steps"], steps);
        }
    }

    #[test]
    fn intent_errors_stop_without_retries() {
        for error in ["INPUT_JOURNAL_FAILED", "USB_SESSION_CHANGED"] {
            let (result, actions, checks) = run_with(
                false,
                |name| if name == "intent" { Err(error) } else { Ok(()) },
                |_| false,
            );
            assert_eq!(
                names(&actions),
                vec!["transport", "claim", "screen", "intent"]
            );
            assert_eq!(checks, 3);
            assert_eq!(result["status"], "failed");
            assert_eq!(result["step"], "settings_intent");
            assert_eq!(result["code"], error);
            assert_eq!(result["safe_retry"], false);
            assert_eq!(
                result["steps"],
                json!([
                    {"id": "transport", "status": "succeeded"},
                    {"id": "settings_screen", "status": "succeeded"},
                    {"id": "settings_intent", "status": "failed", "code": error}
                ])
            );
        }
    }

    #[test]
    fn cancellation_is_not_checked_after_intent() {
        let cancelled = Cell::new(false);
        let mut checks = 0;
        let mut actions = Vec::new();
        let result = run(
            "SERIAL",
            false,
            |name| {
                actions.push(name.to_owned());
                if name == "intent" {
                    cancelled.set(true);
                }
                Ok(())
            },
            || {
                checks += 1;
                cancelled.get()
            },
        );
        assert_eq!(
            names(&actions),
            vec!["transport", "claim", "screen", "intent", "open"]
        );
        assert_eq!(checks, 3);
        assert_eq!(result["status"], "succeeded");
        assert_eq!(result["step"], "settings_open");
        assert_eq!(result["safe_retry"], true);
    }

    #[test]
    fn open_failure_is_always_unknown_without_retry() {
        for embedded in [false, true] {
            for error in [
                "PROBE_FAILED",
                "USB_DISCONNECTED",
                "USB_SESSION_CHANGED",
                "SCREEN_ASLEEP",
                "INPUT_JOURNAL_FAILED",
            ] {
                let (result, actions, checks) = run_with(
                    embedded,
                    |name| if name == "open" { Err(error) } else { Ok(()) },
                    |_| false,
                );
                assert_eq!(
                    names(&actions),
                    vec!["transport", "claim", "screen", "intent", "open"]
                );
                assert_eq!(checks, 3);
                assert_eq!(result["status"], "failed");
                assert_eq!(result["step"], "settings_open");
                assert_eq!(result["code"], "INPUT_OUTCOME_UNKNOWN");
                assert_eq!(result["safe_retry"], false);
                let steps = result["steps"].as_array().unwrap();
                assert_eq!(steps.len(), if embedded { 3 } else { 4 });
                assert_eq!(
                    steps.last().unwrap(),
                    &json!({
                        "id": "settings_open",
                        "status": "failed",
                        "code": "INPUT_OUTCOME_UNKNOWN"
                    })
                );
            }
        }
    }
}
