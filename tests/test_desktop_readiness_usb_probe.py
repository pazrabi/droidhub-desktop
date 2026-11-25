import subprocess
from unittest.mock import Mock

import pytest

from desktop.readiness_scenario import ADB_UNAUTHORIZED, PROBE_FAILED, TIMEOUT, USB_DISCONNECTED, ProbeError
from desktop.readiness_usb_probe import USBReadinessProbe


def reply(output="", error="", code=0):
    return subprocess.CompletedProcess([], code, output, error)


def inventory(rows):
    return reply(f"List of devices attached\n{rows}\n")


@pytest.mark.parametrize(
    ("serial", "devices", "error"),
    [
        ("PHONE", "", USB_DISCONNECTED),
        ("PHONE", "PHONE offline usb:1-2 transport_id:7", USB_DISCONNECTED),
        ("PHONE", "PHONE unauthorized usb:1-2 transport_id:7", ADB_UNAUTHORIZED),
        ("PHONE", "PHONE device transport_id:7", PROBE_FAILED),
        ("ADB-SERVICE", "ADB-SERVICE device transport_id:7", PROBE_FAILED),
        ("host:5555", "host:5555 device usb:1-2 transport_id:7", PROBE_FAILED),
        ("emulator-5554", "emulator-5554 device usb:1-2 transport_id:7", PROBE_FAILED),
        ("PHONE", "PHONE device usb:1-2 transport_id:0", PROBE_FAILED),
        ("PHONE", "PHONE device usb:1-2 transport_id:7\nPHONE device usb:1-3 transport_id:9", PROBE_FAILED),
    ],
)
def test_invalid_transport_never_runs_shell(serial, devices, error):
    runner = Mock(return_value=inventory(devices))
    with pytest.raises(ProbeError, match=error):
        USBReadinessProbe("adb", runner).battery_level(serial, timeout=1)
    assert runner.call_count == 1


@pytest.mark.parametrize(("battery_reply", "error"), [
    (reply("level: 101"), PROBE_FAILED),
    (reply("level: -2"), PROBE_FAILED),
    (reply("level: 24%"), PROBE_FAILED),
    (reply(error="error: device not found", code=1), USB_DISCONNECTED),
    (subprocess.TimeoutExpired("adb", 1), TIMEOUT),
])
def test_battery_interprets_errors_and_uses_exact_transport(battery_reply, error):
    runner = Mock(side_effect=[inventory("PHONE device usb:1-2 transport_id:7"), battery_reply])
    with pytest.raises(ProbeError, match=error):
        USBReadinessProbe("adb", runner).battery_level("PHONE", timeout=1)
    assert runner.call_args.args[0] == ["adb", "-t", "7", "shell", "dumpsys", "battery"]
