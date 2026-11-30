from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from desktop.device_input import DeviceInputBusyError, claim_device_input
from desktop.readiness_runtime import create_usb_runner
from desktop.run_store import RunStore


def test_settings_unknown_is_journaled_and_reconciled_without_resend(tmp_path, monkeypatch):
    monkeypatch.setattr("desktop.device_input.get_default_storage_dir", lambda: tmp_path)
    path = tmp_path / "runs.sqlite3"
    probe = Mock()
    probe.check_transport.return_value = SimpleNamespace(transport_id="5")
    probe.android_display_awake.return_value = True
    probe.android_settings_visible.side_effect = [False, False, True]
    with RunStore(path) as store:
        def open_settings(*_args, **_kwargs):
            assert store.has_unsettled_settings_input("PHONE")

        probe.open_android_settings.side_effect = open_settings
        runner = create_usb_runner(path, store, lambda: probe)
        try:
            def run_once(request_id):
                run_id = runner.start(
                    ["PHONE"], scenario="settings_check", request_id=request_id,
                    transport_ids={"PHONE": "5"},
                    execution_plan={"route": "usb", "excluded": [], "adb_server_instance": "a" * 64},
                )
                runner.wait()
                assert runner.last_store_error is None
                return runner.snapshot(run_id)["targets"][0]["result"]

            with claim_device_input("PHONE"):
                assert run_once("blocked")["code"] == "USB_INPUT_BUSY"
                with pytest.raises(DeviceInputBusyError):
                    with claim_device_input("PHONE"):
                        pytest.fail("A second owner obtained the device")
            probe.open_android_settings.assert_not_called()

            assert run_once("intent")["code"] == "INPUT_OUTCOME_UNKNOWN"
            assert run_once("failed-readback")["safe_retry"] is False
            assert store.has_unsettled_settings_input("PHONE")
            assert run_once("successful-readback")["step"] == "settings_reconciled"
            assert not store.has_unsettled_settings_input("PHONE")
            probe.open_android_settings.assert_called_once()
        finally:
            runner.close()


def test_full_diagnostics_reports_control_and_reconciles_without_resend(tmp_path, monkeypatch):
    monkeypatch.setattr("desktop.device_input.get_default_storage_dir", lambda: tmp_path)
    path = tmp_path / "runs.sqlite3"
    probe = Mock()
    transport = SimpleNamespace(transport_id="5")
    probe.check_transport.return_value = transport
    probe.android_version.return_value = "14"
    probe.boot_status.return_value = {"completed": True}
    probe.battery_details.return_value = {"level": 80, "health": "good", "temperature_c": 30, "charging": True}
    probe.storage_info.return_value = {"free_bytes": 1, "total_bytes": 2}
    probe.memory_info.return_value = {"available_bytes": 1, "total_bytes": 2}
    probe.network_summary.return_value = {"transport": None}
    probe.frame_size.return_value = (64, 32)
    probe.hardware_features.return_value = {
        "declared": dict.fromkeys(("camera", "microphone", "speakers", "wifi", "bluetooth", "touchscreen"), True),
    }
    probe.android_display_awake.return_value = True
    probe.android_settings_visible.side_effect = [False, True, True]
    scope = {
        "transport_ids": {"PHONE": "5"},
        "execution_plan": {"route": "usb", "excluded": [], "adb_server_instance": "a" * 64},
    }
    with RunStore(path) as store:
        runner = create_usb_runner(path, store, lambda: probe)
        try:
            def run_once(request_id, **options):
                run_id = runner.start(["PHONE"], scenario="full_diagnostics", request_id=request_id, **options)
                runner.wait()
                assert runner.last_store_error is None
                return runner.snapshot(run_id)["targets"][0]["result"]

            assert run_once("read-only")["status"] == "succeeded"
            with pytest.raises(ValueError, match="подтвердите USB-сессию"):
                run_once("unconfirmed", check_control=True)

            with claim_device_input("PHONE"):
                blocked = run_once("blocked", check_control=True, **scope)
            assert blocked["steps"][-1] == {"id": "control", "status": "failed", "code": "USB_INPUT_BUSY"}
            probe.open_android_settings.assert_not_called()

            failed = run_once("unknown", check_control=True, min_battery=90, **scope)
            assert failed["code"] == "INPUT_OUTCOME_UNKNOWN"
            assert failed["safe_retry"] is False
            assert failed["battery"] == 80
            assert [step["id"] for step in failed["steps"]].count("transport") == 1
            assert store.has_unsettled_settings_input("PHONE")

            reconciled = run_once("reconciled", check_control=True, **scope)
            assert reconciled["status"] == "succeeded"
            assert reconciled["steps"][-1]["id"] == "settings_reconciled"
            assert not store.has_unsettled_settings_input("PHONE")
            probe.open_android_settings.assert_called_once()

            success = run_once("confirmed", check_control=True, **scope)
            assert success["status"] == "succeeded"
            assert success["steps"][-1] == {"id": "settings_open", "status": "succeeded", "code": "SETTINGS_VISIBLE"}

            probe.check_transport.side_effect = [transport, SimpleNamespace(transport_id="6")]
            replugged = run_once("replugged", check_control=True, **scope)
            assert replugged["code"] == "USB_SESSION_CHANGED"
            assert replugged["safe_retry"] is False
            assert probe.open_android_settings.call_count == 2
        finally:
            runner.close()
