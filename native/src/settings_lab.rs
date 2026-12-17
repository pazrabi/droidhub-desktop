use super::*;
use crate::{
    input, runner,
    usb::{Device, Session},
};
use std::path::Path;

const SERIAL: &str = "A";
const TRANSPORT: &str = "7";
const DEVICES: &str = "A device usb:1 transport_id:7";
const SETTINGS_COMMAND: &str =
    "exec:am start -W -a android.settings.SETTINGS -p com.android.settings";

fn run_target(
    fake: &FakeAdb,
    dir: &Path,
    embedded: bool,
    cancelled: impl Fn() -> bool,
) -> serde_json::Value {
    crate::with_test_adb(fake.addr(), || {
        let session = Session::open().unwrap();
        let device = Device::new(SERIAL, TRANSPORT);
        runner::settings_target(&device, SERIAL, &session, dir, embedded, cancelled)
    })
}

fn am_starts(commands: &[String]) -> usize {
    commands
        .iter()
        .filter(|command| command.starts_with("exec:am start -W"))
        .count()
}

fn exec_commands(commands: &[String]) -> Vec<&str> {
    commands
        .iter()
        .filter(|command| command.starts_with("exec:"))
        .map(String::as_str)
        .collect()
}

fn step_ids(result: &serde_json::Value) -> Vec<&str> {
    result["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["id"].as_str().unwrap())
        .collect()
}

fn last_step(result: &serde_json::Value) -> &serde_json::Value {
    result["steps"]
        .as_array()
        .unwrap()
        .last()
        .expect("at least one step")
}

fn input_journal_row(dir: &Path, id: &str) -> (String, String) {
    let path = dir
        .parent()
        .expect("device-input parent")
        .join("usb-input.sqlite3");
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.query_row(
        "SELECT action, status FROM input_commands WHERE id=?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

fn assert_open_success(fake: &FakeAdb, dir: &Path, embedded: bool) {
    let mark = fake.command_count();
    let result = run_target(fake, dir, embedded, || false);

    assert_eq!(result["device_id"], SERIAL);
    assert_eq!(result["route"], "usb");
    assert_eq!(result["status"], "succeeded");
    assert_eq!(result["step"], "settings_open");
    assert!(result["code"].is_null());
    assert_eq!(result["safe_retry"], true);

    let expected_steps: Vec<&str> = if embedded {
        vec!["settings_screen", "settings_intent", "settings_open"]
    } else {
        vec![
            "transport",
            "settings_screen",
            "settings_intent",
            "settings_open",
        ]
    };
    assert_eq!(step_ids(&result), expected_steps);
    let steps = result["steps"].as_array().unwrap();
    assert!(steps.iter().all(|step| step["status"] == "succeeded"));
    let open = last_step(&result);
    assert_eq!(open["id"], "settings_open");
    assert_eq!(open["status"], "succeeded");
    assert_eq!(open["code"], "SETTINGS_VISIBLE");

    let commands = fake.commands_since(mark);
    assert_eq!(am_starts(&commands), 1);
    assert_eq!(
        exec_commands(&commands),
        vec![
            "exec:dumpsys power",
            SETTINGS_COMMAND,
            "exec:dumpsys window displays",
        ]
    );
    assert!(input::pending(dir, SERIAL).unwrap().is_none());
}

#[test]
fn success_opens_settings_once_with_ordered_steps() {
    for embedded in [false, true] {
        let fake = FakeAdb::new(DEVICES);
        fake.set_settings(true, true);
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("device-input");
        assert_open_success(&fake, &dir, embedded);
    }
}

#[test]
fn sleeping_screen_fails_without_sending_settings() {
    let fake = FakeAdb::new(DEVICES);
    fake.set_settings(false, false);
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("device-input");

    let mark = fake.command_count();
    let result = run_target(&fake, &dir, false, || false);

    assert_eq!(result["status"], "failed");
    assert_eq!(result["step"], "settings_screen");
    assert_eq!(result["code"], "SCREEN_ASLEEP");
    assert_eq!(result["safe_retry"], true);
    assert_eq!(step_ids(&result), vec!["transport", "settings_screen"]);
    let asleep = last_step(&result);
    assert_eq!(asleep["id"], "settings_screen");
    assert_eq!(asleep["status"], "failed");
    assert_eq!(asleep["code"], "SCREEN_ASLEEP");

    let commands = fake.commands_since(mark);
    assert_eq!(am_starts(&commands), 0);
    assert_eq!(exec_commands(&commands), vec!["exec:dumpsys power"]);
    assert!(input::pending(&dir, SERIAL).unwrap().is_none());
}

#[test]
fn invisible_focus_leaves_pending_open_settings() {
    let fake = FakeAdb::new(DEVICES);
    fake.set_settings(true, false);
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("device-input");

    let mark = fake.command_count();
    let result = run_target(&fake, &dir, false, || false);

    assert_eq!(result["status"], "failed");
    assert_eq!(result["step"], "settings_open");
    assert_eq!(result["code"], "INPUT_OUTCOME_UNKNOWN");
    assert_eq!(result["safe_retry"], false);
    assert_eq!(
        step_ids(&result),
        vec![
            "transport",
            "settings_screen",
            "settings_intent",
            "settings_open"
        ]
    );
    let steps = result["steps"].as_array().unwrap();
    assert_eq!(steps[0]["status"], "succeeded");
    assert_eq!(steps[1]["status"], "succeeded");
    assert_eq!(steps[2]["status"], "succeeded");
    let open = last_step(&result);
    assert_eq!(open["id"], "settings_open");
    assert_eq!(open["status"], "failed");
    assert_eq!(open["code"], "INPUT_OUTCOME_UNKNOWN");

    let commands = fake.commands_since(mark);
    assert_eq!(am_starts(&commands), 1);
    assert_eq!(
        exec_commands(&commands),
        vec![
            "exec:dumpsys power",
            SETTINGS_COMMAND,
            "exec:dumpsys window displays",
        ]
    );

    let pending = input::pending(&dir, SERIAL)
        .unwrap()
        .expect("open_settings must remain pending");
    assert_eq!(pending.1, "open_settings");
    assert_eq!(
        input_journal_row(&dir, &pending.0),
        ("open_settings".to_string(), "unknown".to_string())
    );
}

#[test]
fn retry_reads_focus_without_resending_and_reconciles_pending() {
    let fake = FakeAdb::new(DEVICES);
    fake.set_settings(true, false);
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("device-input");

    let first = run_target(&fake, &dir, false, || false);
    assert_eq!(first["status"], "failed");
    assert_eq!(first["code"], "INPUT_OUTCOME_UNKNOWN");
    let pending = input::pending(&dir, SERIAL)
        .unwrap()
        .expect("initial open_settings must be pending");
    assert_eq!(pending.1, "open_settings");
    assert_eq!(
        input_journal_row(&dir, &pending.0),
        ("open_settings".to_string(), "unknown".to_string())
    );
    assert_eq!(am_starts(&fake.commands()), 1);

    // Still invisible: only the focused-window read may run, no new intent.
    let mark = fake.command_count();
    let still_hidden = run_target(&fake, &dir, false, || false);
    assert_eq!(still_hidden["status"], "failed");
    assert_eq!(still_hidden["step"], "settings_reconciled");
    assert_eq!(still_hidden["code"], "INPUT_OUTCOME_UNKNOWN");
    assert_eq!(still_hidden["safe_retry"], false);
    let reconciled = last_step(&still_hidden);
    assert_eq!(reconciled["id"], "settings_reconciled");
    assert_eq!(reconciled["status"], "failed");
    assert_eq!(reconciled["code"], "INPUT_OUTCOME_UNKNOWN");
    assert!(!step_ids(&still_hidden).contains(&"settings_intent"));
    assert!(!step_ids(&still_hidden).contains(&"settings_open"));
    let commands = fake.commands_since(mark);
    assert_eq!(am_starts(&commands), 0);
    assert!(commands
        .iter()
        .any(|command| command == "exec:dumpsys window displays"));
    assert_eq!(input::pending(&dir, SERIAL).unwrap(), Some(pending.clone()));
    assert_eq!(
        input_journal_row(&dir, &pending.0),
        ("open_settings".to_string(), "unknown".to_string())
    );

    // Settings become visible: reconcile the existing intent without replaying it.
    fake.set_settings(true, true);
    let mark = fake.command_count();
    let visible = run_target(&fake, &dir, false, || false);
    assert_eq!(visible["status"], "succeeded");
    assert_eq!(visible["step"], "settings_reconciled");
    assert!(visible["code"].is_null());
    assert_eq!(visible["safe_retry"], true);
    let reconciled = last_step(&visible);
    assert_eq!(reconciled["id"], "settings_reconciled");
    assert_eq!(reconciled["status"], "succeeded");
    assert_eq!(reconciled["code"], "SETTINGS_VISIBLE");
    assert!(!step_ids(&visible).contains(&"settings_intent"));
    assert!(!step_ids(&visible).contains(&"settings_open"));
    let commands = fake.commands_since(mark);
    assert_eq!(am_starts(&commands), 0);
    assert!(commands
        .iter()
        .any(|command| command == "exec:dumpsys window displays"));
    assert_eq!(am_starts(&fake.commands()), 1);
    assert!(input::pending(&dir, SERIAL).unwrap().is_none());
    assert_eq!(
        input_journal_row(&dir, &pending.0),
        ("open_settings".to_string(), "reconciled".to_string())
    );
}

#[test]
fn earlier_pending_tap_is_preserved_and_blocks_settings() {
    let fake = FakeAdb::new(DEVICES);
    fake.set_settings(true, true);
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("device-input");

    let lease = input::claim(&dir, SERIAL).unwrap();
    let tap_id = lease.begin("tap").unwrap();
    drop(lease);
    let pending = input::pending(&dir, SERIAL).unwrap();
    assert_eq!(pending, Some((tap_id.clone(), "tap".to_string())));

    let mark = fake.command_count();
    let result = run_target(&fake, &dir, false, || false);

    assert_eq!(result["status"], "failed");
    assert_eq!(result["code"], "INPUT_BUSY_OR_PENDING");
    assert_eq!(result["safe_retry"], false);
    assert_eq!(input::pending(&dir, SERIAL).unwrap(), pending);
    assert_eq!(
        input_journal_row(&dir, &tap_id),
        ("tap".to_string(), "unknown".to_string())
    );
    let commands = fake.commands_since(mark);
    assert_eq!(am_starts(&commands), 0);
    assert!(commands.iter().all(|command| !command.starts_with("exec:")));
}

#[test]
fn transport_change_fails_without_sending_settings() {
    let fake = FakeAdb::new(DEVICES);
    fake.set_settings(true, true);
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("device-input");

    let (result, commands) = crate::with_test_adb(fake.addr(), || {
        let session = Session::open().unwrap();
        let device = Device::new(SERIAL, TRANSPORT);
        fake.set_devices("A device usb:2 transport_id:9");
        let mark = fake.command_count();
        let result = runner::settings_target(&device, SERIAL, &session, &dir, false, || false);
        (result, fake.commands_since(mark))
    });

    assert_eq!(result["status"], "failed");
    assert_eq!(result["step"], "transport");
    assert_eq!(result["code"], "USB_SESSION_CHANGED");
    assert_eq!(result["safe_retry"], false);
    let failed = last_step(&result);
    assert_eq!(failed["id"], "transport");
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["code"], "USB_SESSION_CHANGED");
    assert_eq!(am_starts(&commands), 0);
    assert!(commands.iter().all(|command| !command.starts_with("exec:")));
    assert!(input::pending(&dir, SERIAL).unwrap().is_none());
}

#[test]
fn held_input_lease_blocks_settings() {
    let fake = FakeAdb::new(DEVICES);
    fake.set_settings(true, true);
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("device-input");

    let lease = input::claim(&dir, SERIAL).unwrap();
    let mark = fake.command_count();
    let result = run_target(&fake, &dir, false, || false);

    assert_eq!(result["status"], "failed");
    assert_eq!(result["code"], "INPUT_BUSY_OR_PENDING");
    assert_eq!(result["safe_retry"], false);
    let commands = fake.commands_since(mark);
    assert_eq!(am_starts(&commands), 0);
    assert!(commands.iter().all(|command| !command.starts_with("exec:")));
    assert!(input::pending(&dir, SERIAL).unwrap().is_none());
    drop(lease);
}

#[test]
fn cancellation_before_start_sends_nothing() {
    let fake = FakeAdb::new(DEVICES);
    fake.set_settings(true, true);
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("device-input");

    let result = run_target(&fake, &dir, false, || true);

    assert_eq!(result["status"], "cancelled");
    assert!(result["code"].is_null());
    assert!(result["steps"].as_array().unwrap().is_empty());
    assert_eq!(fake.commands(), ["host:track-devices-l"]);
    assert!(input::pending(&dir, SERIAL).unwrap().is_none());
}
