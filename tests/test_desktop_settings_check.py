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
