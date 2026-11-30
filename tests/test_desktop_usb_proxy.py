from dataclasses import replace
import subprocess
from unittest.mock import MagicMock, patch

import pytest

from desktop.adb_client import AdbClient, DeviceInfo
from desktop.usb_proxy import run_proxy_action, validate_proxy_endpoint


@pytest.fixture(autouse=True)
def isolate_server_probe(monkeypatch):
    monkeypatch.setattr("desktop.usb_proxy.local_adb_server_instance", lambda: None)


@pytest.mark.parametrize(
    "value,valid",
    [
        ("192.0.2.1:1", True), ("proxy.example:65535", True),
        ("[::1]:8080", False), ("http://proxy:80", False),
        ("a@proxy:80", False), ("a;id:80", False), ("proxy:65536", False),
        ("999.1.2.3:80", False), ("proxy:80\n", False), ("прокси:80", False),
        ("proxy:" + "9" * 5000, False),
    ],
)
def test_proxy_endpoint_requires_plain_host_and_port(value, valid):
    assert validate_proxy_endpoint(value) is valid


def phone(serial="USB_A", transport_id="11"):
    return DeviceInfo(
        serial=serial, state="device", state_display="Готов",
        is_network=False, connection_type="USB", is_ready=True,
        usb_info="1-1", transport_id=transport_id,
    )


def test_apply_is_pinned_and_partial_results_keep_order():
    adb = MagicMock(spec=AdbClient("adb"))
    adb.adb_path = "adb"
    target = phone()
    protected = phone("USB_B", "12")
    remote = replace(phone("host:5555", "13"), usb_info=None, is_network=True)
    adb.list_devices.return_value = [target, protected, remote]
    values = {}

    def runner(argv, **kwargs):
        assert argv[2:5] == ["shell", "settings", "get"] or argv[2:5] == ["shell", "settings", "put"]
        tid, key = argv[1], argv[6]
        assert argv[0] == "-t"
        if argv[4] == "put":
            values[tid, key] = argv[7]
            return subprocess.CompletedProcess(argv, 0, b"", b"")
        configured = values.get((tid, key), "null")
        if tid == "12" and key == "global_http_proxy_pac":
            configured = "https://proxy.example/autoconfig?credential=private"
        return subprocess.CompletedProcess(argv, 0, configured.encode(), b"")

    with patch("desktop.usb_proxy.subprocess.run", side_effect=lambda argv, **kw: runner(argv[1:], **kw)):
        results = run_proxy_action(adb, ["USB_B", "USB_A", "host:5555", "USB_A"], "apply", "proxy.example:80")
        assert [(r.serial, r.ok) for r in results] == [("USB_B", False), ("USB_A", True), ("host:5555", False)]
        assert "private" not in results[0].message
        assert values == {("11", "http_proxy"): "proxy.example:80"}
        result, = run_proxy_action(adb, ["USB_A"], "clear")

    assert result.ok
    assert values == {("11", "http_proxy"): ":0"}


def test_invalid_values_and_replaced_transport_do_not_call_adb_settings():
    adb = MagicMock(spec=AdbClient("adb"))
    with patch("desktop.usb_proxy.subprocess.run") as command:
        assert not run_proxy_action(adb, ["USB_A"], "apply", "proxy:80;id")[0].ok
        adb.list_devices.assert_not_called()
        adb.list_devices.side_effect = [[phone()], [phone(transport_id="99")]]
        assert not run_proxy_action(adb, ["USB_A"], "apply", "proxy:80")[0].ok
        command.assert_not_called()


def test_proxy_conflict_with_unselected_route_on_recheck_blocks_settings():
    adb = MagicMock(spec=AdbClient("adb"))
    target = phone()
    remote = replace(phone("host:5555"), usb_info=None, is_network=True)
    adb.list_devices.side_effect = [[target], [target, remote]]
    with patch("desktop.usb_proxy.subprocess.run") as command:
        result, = run_proxy_action(adb, ["USB_A"], "apply", "proxy:80")
    assert not result.ok
    assert "однозначно определить" in result.message
    command.assert_not_called()
