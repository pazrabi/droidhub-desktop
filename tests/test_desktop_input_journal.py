import sqlite3
import subprocess

import pytest

from desktop.device_input import claim_device_input, device_input_journal
from desktop.input_journal import InputJournalError
from desktop.readiness_scenario import ProbeError, USB_SESSION_CHANGED
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.run_cli import main
from scripts.snapshot_desktop_storage import restore, snapshot


def test_sent_command_timeout_survives_reopen_and_blocks_other_inputs(tmp_path, monkeypatch, capsys):
    monkeypatch.setattr("desktop.device_input.get_default_storage_dir", lambda: tmp_path)
    journal = device_input_journal()

    def adb(args, **kwargs):
        if args[1:] == ["devices", "-l"]:
            return subprocess.CompletedProcess(args, 0, "List of devices attached\nPHONE device usb:1-1 transport_id:5\n", "")
        if args[3:] == ["get-serialno"]:
            return subprocess.CompletedProcess(args, 0, "PHONE\n", "")
        intent = journal.pending("PHONE")
        assert intent is not None and intent.action == "input_text"
        raise subprocess.TimeoutExpired(args, kwargs["timeout"])

    probe = USBReadinessProbe("adb", runner=adb, transport_ids={"PHONE": "5"}, input_journal=journal)
    with claim_device_input("PHONE"):
        with pytest.raises(ProbeError) as error:
            probe.input_text("PHONE", "fixture-secret", expected_transport_id="5")
        assert error.value.code == "INPUT_OUTCOME_UNKNOWN"

    recovered = device_input_journal()
    pending = recovered.pending("PHONE")
    assert pending is not None
    with pytest.raises(InputJournalError):
        with claim_device_input("PHONE"):
            pytest.fail("Input was allowed during unresolved command")
    with claim_device_input("OTHER"):
        pass
    assert main(["input-status", "--device", "PHONE", "--json"]) == 0
    assert pending.id in capsys.readouterr().out
    assert main(["input-reconcile", "--device", "PHONE", "--confirm", "OTHER", "--intent", pending.id]) == 1
    assert recovered.pending("PHONE") == pending
    assert b"fixture-secret" not in recovered.path.read_bytes()
    assert b"PHONE" not in recovered.path.read_bytes()

    snapshot(tmp_path, tmp_path / "backup")
    restore(tmp_path / "backup", tmp_path / "restored")
    with sqlite3.connect(tmp_path / "restored" / "usb-input.sqlite3") as db:
        assert db.execute("SELECT id, action, status FROM input_commands").fetchall() == [
            (pending.id, "input_text", "unknown")
        ]
    with claim_device_input("PHONE", reconcile_action="input_text") as owner:
        owner.finish("PHONE", pending, "reconciled")
    with claim_device_input("PHONE"):
        pass


def test_selector_reporting_different_serial_never_sends_command(tmp_path, monkeypatch):
    monkeypatch.setattr("desktop.device_input.get_default_storage_dir", lambda: tmp_path)
    journal = device_input_journal()
    calls = []

    def adb(args, **_kwargs):
        calls.append(args[1:])
        if args[1:] == ["devices", "-l"]:
            return subprocess.CompletedProcess(args, 0, "List of devices attached\nPHONE device usb:1-1 transport_id:5\n", "")
        return subprocess.CompletedProcess(args, 0, "OTHER\n", "")

    probe = USBReadinessProbe("adb", runner=adb, transport_ids={"PHONE": "5"}, input_journal=journal)
    with pytest.raises(ProbeError) as error:
        probe.input_key("PHONE", 3, expected_transport_id="5")
    assert error.value.code == USB_SESSION_CHANGED
    assert calls == [["devices", "-l"], ["-t", "5", "get-serialno"]]
    assert journal.pending("PHONE") is None


def test_changed_adb_after_intent_records_not_sent(tmp_path, monkeypatch):
    monkeypatch.setattr("desktop.device_input.get_default_storage_dir", lambda: tmp_path)
    journal = device_input_journal()
    calls = []

    def adb(args, **_kwargs):
        calls.append(args[1:])
        if args[1:] == ["devices", "-l"]:
            text = "List of devices attached\nPHONE device usb:1-1 transport_id:5\n"
        else:
            text = "PHONE\n"
        return subprocess.CompletedProcess(args, 0, text, "")

    def server_instance(*, timeout):
        return "another" if journal.pending("PHONE") else "initial"

    monkeypatch.setattr("desktop.readiness_usb_probe.local_adb_server_instance", server_instance)
    probe = USBReadinessProbe(
        "adb", runner=adb, transport_ids={"PHONE": "5"}, adb_server_instance="initial", input_journal=journal,
    )
    with claim_device_input("PHONE"):
        with pytest.raises(ProbeError) as error:
            probe.input_key("PHONE", 3, expected_transport_id="5")
        assert error.value.code == USB_SESSION_CHANGED
    assert calls == [["devices", "-l"], ["-t", "5", "get-serialno"]]
    with sqlite3.connect(journal.path) as db:
        assert db.execute("SELECT status FROM input_commands").fetchall() == [("not_sent",)]
