from dataclasses import replace
from datetime import datetime, timezone
from queue import SimpleQueue
import subprocess
from types import SimpleNamespace

from desktop.android_network import AndroidNetworkSnapshot, NetworkInspectionResult, inspect_android_network
from desktop.android_network_parse import ConnectivityReading
from desktop.proxy_dialog import _inspect_network
from tests.test_desktop_usb_proxy import phone


def test_network_inspection_is_usb_pinned_and_optional_probe_timeout_is_local(monkeypatch):
    device = phone()
    adb = SimpleNamespace(adb_path="/fake/adb", list_devices=lambda: [device])
    commands = []

    def run(argv, **_kwargs):
        assert argv[:4] == ["/fake/adb", "-t", "11", "shell"]
        commands.append(argv[4:])
        command = argv[4:]
        if command == ["cmd", "wifi", "status"]:
            raise subprocess.TimeoutExpired(argv, 3)
        if command == ["dumpsys", "connectivity"]:
            text = "Active default network: none\nCurrent Networks:\n\nStatus for known UIDs:\n"
        else:
            assert command == ["settings", "get", "global", "private_dns_mode"]
            text = "hostname\n"
        return subprocess.CompletedProcess(argv, 0, text.encode(), b"")

    monkeypatch.setattr("desktop.android_network.subprocess.run", run)
    result = inspect_android_network(adb, device.serial)
    assert len(commands) == 3
    assert result.snapshot is not None
    assert result.snapshot.connectivity.default_transport == "NONE"
    assert result.snapshot.wifi_connected is None
    assert result.snapshot.private_dns_mode == "hostname"
    assert result.snapshot.checked_at.tzinfo == timezone.utc


def test_network_inspection_discards_result_if_target_changed(monkeypatch):
    device = phone()
    inventories = iter([[device], [replace(device, transport_id="12")]])
    adb = SimpleNamespace(adb_path="/fake/adb", list_devices=lambda: next(inventories))
    monkeypatch.setattr(
        "desktop.android_network._read",
        lambda *args: 'Wifi is connected to "Example lab"\n',
    )
    result = inspect_android_network(adb, device.serial)
    assert result.snapshot is None
    assert "изменилось" in result.message


def test_no_shell_reads_for_ambiguous_usb_identity(monkeypatch):
    device = phone()
    adb = SimpleNamespace(adb_path="/fake/adb", list_devices=lambda: [device, device])

    def unexpected(*_args):
        raise AssertionError("ADB shell invoked despite ambiguous USB identity")

    monkeypatch.setattr("desktop.android_network._read", unexpected)
    assert inspect_android_network(adb, device.serial).snapshot is None


def test_unsupported_outputs_are_not_reported_as_verified(monkeypatch):
    adb = SimpleNamespace(adb_path="/fake/adb", list_devices=lambda: [phone()])
    monkeypatch.setattr("desktop.android_network._read", lambda *_args: "OEM output unavailable")
    result = inspect_android_network(adb, phone().serial)
    assert result.snapshot is None
    assert "не предоставил" in result.message


def test_dialog_network_callback_keeps_target_and_hides_exception_details():
    results = SimpleQueue()
    reading = AndroidNetworkSnapshot(ConnectivityReading(), None, None, "off", datetime.now(timezone.utc))
    _inspect_network(lambda serial: NetworkInspectionResult(serial, reading), "USB_A", results)
    assert results.get_nowait() == NetworkInspectionResult("USB_A", reading)

    def failing(_serial):
        raise ValueError("private ADB output")

    _inspect_network(failing, "USB_B", results)
    failure = results.get_nowait()
    assert failure.serial == "USB_B"
    assert failure.snapshot is None
    assert "private" not in failure.message


def test_dialog_shows_network_reading_for_selected_phone(tmp_path):
    import tkinter as tk
    from time import monotonic, sleep

    import pytest

    from desktop.network_profiles import NetworkProfiles, NetworkResult
    from desktop.proxy_dialog import USBProxyDialog

    try:
        root = tk.Tk()
    except tk.TclError as exc:
        pytest.skip(f"Графическая сессия Tk недоступна: {exc}")

    def wait(dialog):
        deadline = monotonic() + 2
        while dialog._action is not None and monotonic() < deadline:
            root.update()
            sleep(0.01)
        assert dialog._action is None

    calls = []
    reading = AndroidNetworkSnapshot(
        ConnectivityReading(default_transport="WIFI", vpn=True, dns_servers=("192.0.2.53",)),
        True, "Lab", "opportunistic", datetime.now(timezone.utc),
    )

    def read_network(serial):
        calls.append(serial)
        return NetworkInspectionResult(serial, reading)

    targets = [("USB_A", "Phone A"), ("USB_B", "Phone B")]
    root.withdraw()
    try:
        dialog = USBProxyDialog(
            root, targets,
            lambda *_args, **_kwargs: [NetworkResult(serial, True, "", "read") for serial, _ in targets],
            profiles=NetworkProfiles(SimpleNamespace(), tmp_path / "profiles.db"),
            read_network=read_network,
        )
        wait(dialog)
        dialog.tree.selection_set("USB_B")
        dialog._start("inspect")
        wait(dialog)
        assert calls == ["USB_B"]
        text = dialog._network_summary.cget("text")
        assert "Lab" in text and "192.0.2.53" in text and "VPN · Обнаружен" in text
        dialog.tree.selection_set("USB_A")
        dialog._show_network_summary()
        assert dialog._network_summary.cget("text") == "Wi-Fi, DNS и VPN не проверены."
    finally:
        root.destroy()
