"""Чтение состояния и проверка кадра через подтверждённый USB-транспорт."""

from __future__ import annotations

from io import BytesIO
import re
import subprocess
import sys
from time import monotonic

from desktop.adb_client import (
    DeviceInfo,
    NO_CONSOLE,
    apply_windows_usb_enrichment,
    parse_adb_devices_output,
)
from desktop.readiness_scenario import (
    ADB_UNAUTHORIZED, INVALID_FRAME, MAX_FRAME_PIXELS,
    PROBE_FAILED, TIMEOUT, USB_DISCONNECTED, ProbeError,
)
from desktop.usb_screen import MAX_PNG_BYTES
from desktop.windows_adb import read_local_transport_types


class USBReadinessProbe:
    def __init__(self, adb_path: str, runner=None) -> None:
        self._adb_path = adb_path
        self._run = runner if runner is not None else subprocess.run

    def _adb(self, args: list[str], deadline: float, *, binary: bool = False) -> str | bytes:
        remaining = deadline - monotonic()
        if remaining <= 0:
            raise ProbeError(TIMEOUT)
        try:
            output_options = {} if binary else {"text": True, "encoding": "utf-8", "errors": "replace"}
            result = self._run(
                [self._adb_path, *args], capture_output=True,
                timeout=remaining, **output_options, **NO_CONSOLE,
            )
        except subprocess.TimeoutExpired:
            raise ProbeError(TIMEOUT) from None
        except OSError:
            raise ProbeError(PROBE_FAILED) from None
        if result.returncode != 0:
            stderr = result.stderr or ""
            if isinstance(stderr, bytes):
                stderr = stderr.decode("utf-8", errors="replace")
            detail = stderr.lower() if binary else f"{stderr} {result.stdout or ''}".lower()
            if "unauthorized" in detail:
                raise ProbeError(ADB_UNAUTHORIZED)
            if args[0] == "-t" and any(word in detail for word in (
                "offline", "not found", "no devices", "closed", "disconnected",
            )):
                raise ProbeError(USB_DISCONNECTED)
            raise ProbeError(PROBE_FAILED)
        return result.stdout or (b"" if binary else "")

    def _transport(self, device_id: str, deadline: float) -> DeviceInfo:
        devices = parse_adb_devices_output(self._adb(["devices", "-l"], deadline))
        # Единый источник классификации USB/SOCKET для Windows: применяем то же
        # уточнение, что и AdbClient.list_devices(), до проверки usb_info.
        # Уточнение нужно только если есть устройства без явного usb: и не сетевые.
        if sys.platform == "win32" and any(
            not d.usb_info and not d.is_network for d in devices
        ):
            # Проверяем бюджет до TCP-коннекта: просроченный дедлайн запрещает вызов.
            remaining = deadline - monotonic()
            if remaining <= 0:
                raise ProbeError(TIMEOUT)
            transport_types = read_local_transport_types(timeout=min(remaining, 1.0))
            if monotonic() >= deadline:
                raise ProbeError(TIMEOUT)
            apply_windows_usb_enrichment(devices, transport_types)
        matches = [device for device in devices if device.serial == device_id]
        if not matches:
            raise ProbeError(USB_DISCONNECTED)
        if len(matches) != 1:
            raise ProbeError(PROBE_FAILED)
        device = matches[0]
        if device.is_network or device.serial.startswith("emulator-") or not device.usb_info:
            raise ProbeError(PROBE_FAILED)
        if device.state == "unauthorized":
            raise ProbeError(ADB_UNAUTHORIZED)
        if not device.is_ready:
            raise ProbeError(USB_DISCONNECTED)
        if not re.fullmatch(r"[1-9][0-9]*", device.transport_id or ""):
            raise ProbeError(PROBE_FAILED)
        return device

    def check_transport(self, device_id: str, *, timeout: float) -> DeviceInfo:
        return self._transport(device_id, monotonic() + timeout)

    def _read(self, device_id: str, deadline: float, args: list[str], *, binary: bool = False) -> str | bytes:
        transport = self._transport(device_id, deadline)
        return self._adb(["-t", str(transport.transport_id), *args], deadline, binary=binary)

    def android_version(self, device_id: str, *, timeout: float) -> str:
        output = self._read(device_id, monotonic() + timeout, ["shell", "getprop", "ro.build.version.release"])
        if not isinstance(output, str) or not output.strip():
            raise ProbeError(PROBE_FAILED)
        return output.strip()

    def battery_level(self, device_id: str, *, timeout: float) -> int:
        output = self._read(device_id, monotonic() + timeout, ["shell", "dumpsys", "battery"])
        if not isinstance(output, str):
            raise ProbeError(PROBE_FAILED)
        match = re.search(r"^[ \t]*level:[ \t]*([0-9]{1,3})[ \t]*\r?$", output, re.MULTILINE)
        if not match or int(match[1]) > 100:
            raise ProbeError(PROBE_FAILED)
        return int(match[1])

    def frame_size(self, device_id: str, *, timeout: float) -> tuple[int, int]:
        """Проверить PNG в памяти и вернуть только его ширину и высоту."""
        from PIL import Image

        deadline = monotonic() + timeout
        raw = self._read(device_id, deadline, ["exec-out", "screencap", "-p"], binary=True)
        if not isinstance(raw, bytes) or not 0 < len(raw) <= MAX_PNG_BYTES:
            raise ProbeError(INVALID_FRAME)
        try:
            with Image.open(BytesIO(raw), formats=["PNG"]) as frame:
                width, height = frame.size
                if width <= 0 or height <= 0 or width * height > MAX_FRAME_PIXELS:
                    raise ProbeError(INVALID_FRAME)
                frame.verify()
            with Image.open(BytesIO(raw), formats=["PNG"]) as frame:
                frame.load()
        except (OSError, ValueError, SyntaxError, Image.DecompressionBombError):
            raise ProbeError(INVALID_FRAME) from None
        if monotonic() >= deadline:
            raise ProbeError(TIMEOUT)
        return width, height
