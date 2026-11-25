"""Чтение сетевого состояния Android по подтверждённому USB-подключению."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timezone
import subprocess

from desktop.adb_client import AdbClient, AdbClientError
from desktop.android_network_parse import ConnectivityReading, parse_connectivity, parse_wifi_status
from desktop.process_flags import NO_CONSOLE
from desktop.usb_proxy import USBProxyError, _target

_MAX_REPORT_BYTES = 1024 * 1024
_DNS_MODES = {"off": "off", "opportunistic": "opportunistic", "hostname": "hostname", "null": "unset"}


@dataclass(frozen=True)
class AndroidNetworkSnapshot:
    connectivity: ConnectivityReading
    wifi_connected: bool | None
    wifi_ssid: str | None
    private_dns_mode: str | None
    checked_at: datetime


@dataclass(frozen=True)
class NetworkInspectionResult:
    serial: str
    snapshot: AndroidNetworkSnapshot | None = None
    message: str = ""


def _read(adb: AdbClient, transport: str, *args: str) -> str:
    try:
        result = subprocess.run(
            [adb.adb_path, "-t", transport, "shell", *args],
            capture_output=True, timeout=3, **NO_CONSOLE,
        )
    except (OSError, subprocess.TimeoutExpired):
        return ""
    if result.returncode or len(result.stdout) > _MAX_REPORT_BYTES:
        return ""
    return result.stdout.decode("utf-8", errors="replace")


def inspect_android_network(adb: AdbClient, serial: str) -> NetworkInspectionResult:
    """Собирает раздельные признаки без обращения к сети с телефона."""
    try:
        transport = _target(adb.list_devices(), serial)
        connectivity = parse_connectivity(_read(adb, transport, "dumpsys", "connectivity"))
        connected, ssid = parse_wifi_status(_read(adb, transport, "cmd", "wifi", "status"))
        dns_mode = _read(adb, transport, "settings", "get", "global", "private_dns_mode").strip()
        if _target(adb.list_devices(), serial) != transport:
            raise USBProxyError("USB-подключение изменилось. Повторите чтение.")
    except USBProxyError as exc:
        return NetworkInspectionResult(serial, message=str(exc))
    except (AdbClientError, OSError):
        return NetworkInspectionResult(serial, message="Не удалось подтвердить USB-подключение.")

    mode = _DNS_MODES.get(dns_mode)
    if (
        connectivity.default_transport is None and connectivity.vpn is None
        and connectivity.dns_servers is None and connectivity.private_dns_active is None
        and connected is None and mode is None
    ):
        return NetworkInspectionResult(serial, message="Android не предоставил сетевые сведения.")
    snapshot = AndroidNetworkSnapshot(connectivity, connected, ssid, mode, datetime.now(timezone.utc))
    return NetworkInspectionResult(serial, snapshot)
