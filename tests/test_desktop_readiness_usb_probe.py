import subprocess
from time import monotonic
from unittest.mock import Mock, patch

import pytest

from desktop.readiness_scenario import ADB_UNAUTHORIZED, PROBE_FAILED, TIMEOUT, USB_DISCONNECTED, USB_SESSION_CHANGED, ProbeError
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
    with (
        patch("desktop.readiness_usb_probe.read_local_transport_types", return_value={}),
        pytest.raises(ProbeError, match=error),
    ):
        USBReadinessProbe("adb", runner).battery_level(serial, timeout=1)
    assert runner.call_count == 1


@pytest.mark.parametrize("other", ["SECOND device usb:1-3", "host:5555 device"])
def test_duplicate_transport_after_confirmation_blocks_command(other):
    phone = "PHONE device usb:1-2 transport_id:7"
    conflict = inventory(f"{phone}\n{other} transport_id:7")
    runner = Mock(side_effect=[inventory(phone), conflict, conflict])
    probe = USBReadinessProbe("adb", runner)

    assert probe.capture_transport_ids(["PHONE"], timeout=1) == {"PHONE": "7"}
    with pytest.raises(ProbeError, match=USB_SESSION_CHANGED):
        probe.battery_level("PHONE", timeout=1, expected_transport_id="7")
    with pytest.raises(ValueError, match=USB_SESSION_CHANGED):
        probe.capture_transport_ids(["PHONE"], timeout=1)
    assert [call.args[0] for call in runner.call_args_list] == [["adb", "devices", "-l"]] * 3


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


# ---------------------------------------------------------------------------
# Тесты Windows-уточнения (единый источник классификации)
# ---------------------------------------------------------------------------

def test_windows_usb_without_usb_field_passes_transport():
    """Windows USB без usb: в выводе проходит _transport() через снимок ADB."""
    runner = Mock(return_value=inventory("WPHONE device transport_id:5"))
    transport_types = {("WPHONE", "5"): "USB"}
    with (
        patch("desktop.readiness_usb_probe.sys.platform", "win32"),
        patch("desktop.readiness_usb_probe.read_local_transport_types", return_value=transport_types),
    ):
        device = USBReadinessProbe("adb", runner).check_transport("WPHONE", timeout=1)
    assert device.serial == "WPHONE"
    assert device.transport_id == "5"
    # usb_info должен быть проставлен уточнением
    assert device.usb_info == "transport:5"
    assert not device.is_network


def test_windows_socket_device_is_rejected():
    """SOCKET-транспорт на Windows отвергается как сетевой (PROBE_FAILED)."""
    runner = Mock(return_value=inventory("WNET device transport_id:9"))
    transport_types = {("WNET", "9"): "SOCKET"}
    with (
        patch("desktop.readiness_usb_probe.sys.platform", "win32"),
        patch("desktop.readiness_usb_probe.read_local_transport_types", return_value=transport_types),
    ):
        with pytest.raises(ProbeError, match=PROBE_FAILED):
            USBReadinessProbe("adb", runner).battery_level("WNET", timeout=1)
    # shell не запускается — только один вызов (devices -l)
    assert runner.call_count == 1


def test_windows_usb_confirmed_runs_shell_via_transport():
    """Подтверждённый Windows USB запускает shell через -t <transport_id>."""
    devices_resp = inventory("WPHONE device transport_id:5")
    battery_resp = reply("  level:  80  ")
    runner = Mock(side_effect=[devices_resp, battery_resp])
    transport_types = {("WPHONE", "5"): "USB"}
    with (
        patch("desktop.readiness_usb_probe.sys.platform", "win32"),
        patch("desktop.readiness_usb_probe.read_local_transport_types", return_value=transport_types),
    ):
        level = USBReadinessProbe("adb", runner).battery_level("WPHONE", timeout=5)
    assert level == 80
    # shell-команда адресована через -t 5
    assert runner.call_args.args[0] == ["adb", "-t", "5", "shell", "dumpsys", "battery"]


def test_windows_changed_transport_id_is_rejected():
    """Если transport_id устройства не совпадает со снимком — usb_info не проставляется."""
    # В выводе transport_id:5, а в снимке только ("WPHONE", "99") → нет совпадения
    runner = Mock(return_value=inventory("WPHONE device transport_id:5"))
    transport_types = {("WPHONE", "99"): "USB"}
    with (
        patch("desktop.readiness_usb_probe.sys.platform", "win32"),
        patch("desktop.readiness_usb_probe.read_local_transport_types", return_value=transport_types),
    ):
        with pytest.raises(ProbeError, match=PROBE_FAILED):
            USBReadinessProbe("adb", runner).battery_level("WPHONE", timeout=1)
    assert runner.call_count == 1


def test_expired_deadline_raises_timeout_before_command():
    """Просроченный бюджет вызывает TIMEOUT до отправки команды."""
    runner = Mock()
    probe = USBReadinessProbe("adb", runner)
    # Дедлайн в прошлом — _adb должна поднять TIMEOUT сразу
    with pytest.raises(ProbeError, match=TIMEOUT):
        probe._adb(["devices", "-l"], monotonic() - 1.0)
    runner.assert_not_called()


@pytest.mark.parametrize(("times", "enrichment_runs"), [([0.0, 1.0], False), ([0.0, 0.1, 1.0], True)])
def test_windows_deadline_expires_during_transport_check(times, enrichment_runs):
    runner = Mock(return_value=inventory("WPHONE device transport_id:5"))
    with (
        patch("desktop.readiness_usb_probe.sys.platform", "win32"),
        patch("desktop.readiness_usb_probe.read_local_transport_types", return_value={}) as read_types,
        patch("desktop.readiness_usb_probe.monotonic", side_effect=times),
    ):
        with pytest.raises(ProbeError, match=TIMEOUT):
            USBReadinessProbe("adb", runner)._transport("WPHONE", deadline=0.5)

    assert read_types.called is enrichment_runs
    assert runner.call_count == 1


def test_windows_socket_overrides_usb_bus_hint():
    runner = Mock(return_value=inventory(
        "WNET device usb:1-2 transport_id:5\nWOTHER device transport_id:6"
    ))
    with (
        patch("desktop.readiness_usb_probe.sys.platform", "win32"),
        patch("desktop.readiness_usb_probe.read_local_transport_types", return_value={("WNET", "5"): "SOCKET"}),
    ):
        with pytest.raises(ProbeError, match=PROBE_FAILED):
            USBReadinessProbe("adb", runner).battery_level("WNET", timeout=1)
    assert runner.call_count == 1


def test_unix_behavior_unchanged_no_enrichment():
    """На не-Windows платформах уточнение не вызывается (Unix-поведение сохранено)."""
    runner = Mock(return_value=inventory("PHONE device usb:1-2 transport_id:7"))
    with (
        patch("desktop.readiness_usb_probe.sys.platform", "linux"),
        patch("desktop.readiness_usb_probe.read_local_transport_types") as mock_rtt,
    ):
        device = USBReadinessProbe("adb", runner).check_transport("PHONE", timeout=1)
    mock_rtt.assert_not_called()
    assert device.serial == "PHONE"
    assert device.usb_info == "1-2"


@pytest.mark.parametrize(("checks", "calls"), [(2, 1), (3, 2)])
def test_server_change_stops_or_discards_read_even_if_transport_id_is_reused(checks, calls):
    instance = "a" * 64
    runner = Mock(side_effect=[inventory("PHONE device usb:1-2 transport_id:7"), reply("level: 40")])
    probe = USBReadinessProbe("adb", runner, transport_ids={"PHONE": "7"}, adb_server_instance=instance)
    with (
        patch("desktop.readiness_usb_probe.local_adb_server_instance", side_effect=[instance] * checks + ["b" * 64]),
        pytest.raises(ProbeError, match=USB_SESSION_CHANGED),
    ):
        probe.battery_level("PHONE", timeout=3)
    assert runner.call_count == calls
