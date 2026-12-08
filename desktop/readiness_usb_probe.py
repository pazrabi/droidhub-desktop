"""Чтение состояния и проверка кадра через подтверждённый USB-транспорт."""

from __future__ import annotations

from collections.abc import Callable
from io import BytesIO
import re
from shlex import quote
import subprocess
import sys
from time import monotonic

from desktop.adb_client import (
    DeviceInfo,
    NO_CONSOLE,
    apply_windows_usb_enrichment,
    has_transport_conflict,
    parse_adb_devices_output,
)
from desktop.adb_server_instance import local_adb_server_instance
from desktop.android_network_parse import parse_connectivity
from desktop.input_journal import InputJournal, InputJournalError
from desktop.readiness_scenario import (
    ADB_UNAUTHORIZED, INVALID_FRAME, MAX_FRAME_PIXELS,
    PROBE_FAILED, TIMEOUT, USB_DISCONNECTED, USB_SESSION_CHANGED, ProbeError,
)
from desktop.scenario_scope import is_transport_id
from desktop.usb_screen import MAX_PNG_BYTES
from desktop.windows_adb import read_local_transport_types


ANDROID_PACKAGE_ID = re.compile(r"(?=.{3,225}$)(?:[A-Za-z_][A-Za-z0-9_]*\.)+[A-Za-z_][A-Za-z0-9_]*")


class USBReadinessProbe:
    def __init__(
        self, adb_path: str, runner=None, *, transport_ids: dict[str, str] | None = None,
        adb_server_instance: str | None = None, input_journal: InputJournal | None = None,
    ) -> None:
        self._adb_path = adb_path
        self._run = runner if runner is not None else subprocess.run
        self._transport_ids = None if transport_ids is None else dict(transport_ids)
        self._adb_server_instance = adb_server_instance
        self._input_journal = input_journal

    @property
    def adb_path(self) -> str:
        return self._adb_path

    def _check_adb_server(self, deadline: float) -> None:
        if self._adb_server_instance is not None:
            remaining = deadline - monotonic()
            if remaining <= 0:
                raise ProbeError(TIMEOUT)
            if local_adb_server_instance(timeout=min(0.5, remaining)) != self._adb_server_instance:
                raise ProbeError(USB_SESSION_CHANGED)

    def _adb(
        self, args: list[str], deadline: float, *, binary: bool = False,
        before_dispatch: Callable[[], None] | None = None,
    ) -> str | bytes:
        self._check_adb_server(deadline)
        remaining = deadline - monotonic()
        if remaining <= 0:
            raise ProbeError(TIMEOUT)
        try:
            output_options = {} if binary else {"text": True, "encoding": "utf-8", "errors": "replace"}
            if before_dispatch is not None:
                before_dispatch()
            result = self._run(
                [self._adb_path, *args], capture_output=True,
                timeout=remaining, **output_options, **NO_CONSOLE,
            )
        except subprocess.TimeoutExpired:
            raise ProbeError(TIMEOUT) from None
        except OSError:
            raise ProbeError(PROBE_FAILED) from None
        self._check_adb_server(deadline)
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

    def _devices(self, deadline: float) -> list[DeviceInfo]:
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
        return devices

    def _find_usb(self, device_id: str, devices: list[DeviceInfo]) -> DeviceInfo:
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
        if not is_transport_id(device.transport_id):
            raise ProbeError(PROBE_FAILED)
        if has_transport_conflict(devices, device.transport_id):
            raise ProbeError(USB_SESSION_CHANGED)
        if self._transport_ids is not None and self._transport_ids.get(device_id) != device.transport_id:
            raise ProbeError(USB_SESSION_CHANGED)
        return device

    def _transport(self, device_id: str, deadline: float) -> DeviceInfo:
        return self._find_usb(device_id, self._devices(deadline))

    def capture_transport_ids(self, serials: list[str], *, timeout: float) -> dict[str, str]:
        devices = self._devices(monotonic() + timeout)
        bindings = {}
        for serial in serials:
            try:
                bindings[serial] = str(self._find_usb(serial, devices).transport_id)
            except ProbeError as exc:
                raise ValueError(f"USB {serial}: {exc.code}") from None
        return bindings

    def check_transport(self, device_id: str, *, timeout: float) -> DeviceInfo:
        return self._transport(device_id, monotonic() + timeout)

    def _read(
        self,
        device_id: str,
        deadline: float,
        args: list[str],
        *,
        binary: bool = False,
        expected_transport_id: str | None = None,
    ) -> str | bytes:
        transport = self._transport(device_id, deadline)
        if expected_transport_id is not None and transport.transport_id != expected_transport_id:
            raise ProbeError(USB_SESSION_CHANGED)
        return self._adb(["-t", str(transport.transport_id), *args], deadline, binary=binary)

    def android_version(
        self, device_id: str, *, timeout: float, expected_transport_id: str | None = None,
    ) -> str:
        output = self._read(
            device_id,
            monotonic() + timeout,
            ["shell", "getprop", "ro.build.version.release"],
            expected_transport_id=expected_transport_id,
        )
        if not isinstance(output, str) or not output.strip():
            raise ProbeError(PROBE_FAILED)
        return output.strip()

    def battery_level(
        self, device_id: str, *, timeout: float, expected_transport_id: str | None = None,
    ) -> int:
        output = self._read(
            device_id, monotonic() + timeout, ["shell", "dumpsys", "battery"],
            expected_transport_id=expected_transport_id,
        )
        return self._parse_battery_level(output)

    @staticmethod
    def _parse_battery_level(output: str | bytes) -> int:
        if not isinstance(output, str):
            raise ProbeError(PROBE_FAILED)
        match = re.search(r"^[ \t]*level:[ \t]*([0-9]{1,3})[ \t]*\r?$", output, re.MULTILINE)
        if not match or int(match[1]) > 100:
            raise ProbeError(PROBE_FAILED)
        return int(match[1])

    def package_installed(
        self, device_id: str, *, package: str, timeout: float, expected_transport_id: str,
    ) -> bool:
        if not ANDROID_PACKAGE_ID.fullmatch(package):
            raise ProbeError(PROBE_FAILED)
        output = self._read(
            device_id, monotonic() + timeout, ["shell", "pm", "list", "packages", "--user", "0", package],
            expected_transport_id=expected_transport_id,
        )
        if not isinstance(output, str) or any(
            line and not line.startswith("package:") for line in output.splitlines()
        ):
            raise ProbeError(PROBE_FAILED)
        return f"package:{package}" in output.splitlines()

    def frame_size(
        self, device_id: str, *, timeout: float, expected_transport_id: str | None = None,
    ) -> tuple[int, int]:
        """Проверить PNG в памяти и вернуть только его ширину и высоту."""
        _, size = self._validated_frame(device_id, timeout=timeout, expected_transport_id=expected_transport_id)
        return size

    def capture_failure_frame(
        self, device_id: str, *, timeout: float, expected_transport_id: str,
    ) -> bytes:
        """Return a validated PNG. The caller decides whether and where to retain it."""
        raw, _ = self._validated_frame(device_id, timeout=timeout, expected_transport_id=expected_transport_id)
        return raw

    def _validated_frame(
        self, device_id: str, *, timeout: float, expected_transport_id: str | None,
    ) -> tuple[bytes, tuple[int, int]]:
        from PIL import Image

        deadline = monotonic() + timeout
        raw = self._read(
            device_id,
            deadline,
            ["exec-out", "screencap", "-p"],
            binary=True,
            expected_transport_id=expected_transport_id,
        )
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
        return raw, (width, height)

    def boot_status(
        self, device_id: str, *, timeout: float, expected_transport_id: str | None = None,
    ) -> dict[str, bool]:
        """Проверить завершение загрузки Android через sys.boot_completed."""
        output = self._read(
            device_id,
            monotonic() + timeout,
            ["shell", "getprop", "sys.boot_completed"],
            expected_transport_id=expected_transport_id,
        )
        if not isinstance(output, str):
            raise ProbeError(PROBE_FAILED)
        val = output.strip()
        if val == "1":
            return {"completed": True}
        if val in ("0", ""):
            return {"completed": False}
        raise ProbeError(PROBE_FAILED)

    def battery_details(
        self, device_id: str, *, timeout: float, expected_transport_id: str | None = None,
    ) -> dict[str, object]:
        """Прочитать уровень заряда, здоровье, температуру и статус зарядки."""
        output = self._read(
            device_id,
            monotonic() + timeout,
            ["shell", "dumpsys", "battery"],
            expected_transport_id=expected_transport_id,
        )
        level = self._parse_battery_level(output)

        health_map = {
            1: "unknown",
            2: "good",
            3: "overheat",
            4: "dead",
            5: "over_voltage",
            6: "failure",
            7: "cold",
        }
        health_match = re.search(r"^[ \t]*health:[ \t]*([0-9]{1,2})[ \t]*\r?$", output, re.MULTILINE)
        health = health_map.get(int(health_match[1]), "unknown") if health_match else None

        temp_match = re.search(r"^[ \t]*temperature:[ \t]*(-?[0-9]{1,5})[ \t]*\r?$", output, re.MULTILINE)
        temperature_c = round(int(temp_match[1]) / 10.0, 1) if temp_match else None

        status_match = re.search(r"^[ \t]*status:[ \t]*([0-9]{1,2})[ \t]*\r?$", output, re.MULTILINE)
        status_code = int(status_match[1]) if status_match else None
        charging = status_code == 2 if status_code in (2, 3, 4, 5) else None

        return {
            "level": level,
            "health": health,
            "temperature_c": temperature_c,
            "charging": charging,
        }

    def storage_info(
        self, device_id: str, *, timeout: float, expected_transport_id: str | None = None,
    ) -> dict[str, int]:
        """Прочитать общий и свободный объём раздела /data в байтах."""
        output = self._read(
            device_id,
            monotonic() + timeout,
            ["shell", "df", "-k", "/data"],
            expected_transport_id=expected_transport_id,
        )
        if not isinstance(output, str) or not output.strip():
            raise ProbeError(PROBE_FAILED)
        lines = [line.strip() for line in output.splitlines() if line.strip()]
        if len(lines) < 2:
            raise ProbeError(PROBE_FAILED)
        # Пропускаем заголовок df и объединяем перенесённые строки данных.
        tokens = " ".join(lines[1:]).split()
        if len(tokens) < 4 or not tokens[1].isdigit() or not tokens[3].isdigit():
            raise ProbeError(PROBE_FAILED)
        total_kb = int(tokens[1])
        free_kb = int(tokens[3])
        if total_kb <= 0 or free_kb > total_kb:
            raise ProbeError(PROBE_FAILED)
        return {
            "total_bytes": total_kb * 1024,
            "free_bytes": free_kb * 1024,
        }

    def memory_info(
        self, device_id: str, *, timeout: float, expected_transport_id: str | None = None,
    ) -> dict[str, int]:
        """Прочитать объём ОЗУ из /proc/meminfo в байтах."""
        output = self._read(
            device_id,
            monotonic() + timeout,
            ["shell", "cat", "/proc/meminfo"],
            expected_transport_id=expected_transport_id,
        )
        if not isinstance(output, str) or not output.strip():
            raise ProbeError(PROBE_FAILED)
        total_match = re.search(r"^MemTotal:\s+([0-9]+)\s+kB\s*$", output, re.MULTILINE)
        avail_match = re.search(r"^MemAvailable:\s+([0-9]+)\s+kB\s*$", output, re.MULTILINE)
        free_match = re.search(r"^MemFree:\s+([0-9]+)\s+kB\s*$", output, re.MULTILINE)
        if not total_match:
            raise ProbeError(PROBE_FAILED)
        total_kb = int(total_match[1])
        if total_kb <= 0:
            raise ProbeError(PROBE_FAILED)
        if avail_match:
            avail_kb = int(avail_match[1])
        elif free_match:
            avail_kb = int(free_match[1])
        else:
            raise ProbeError(PROBE_FAILED)
        if avail_kb > total_kb:
            raise ProbeError(PROBE_FAILED)
        return {
            "total_bytes": total_kb * 1024,
            "available_bytes": avail_kb * 1024,
        }

    def network_summary(
        self, device_id: str, *, timeout: float, expected_transport_id: str | None = None,
    ) -> dict[str, object]:
        """Прочитать сводку сети (транспорт, число DNS, VPN, прокси) без SSID и адресов."""
        deadline = monotonic() + timeout
        conn_output = self._read(
            device_id,
            deadline,
            ["shell", "dumpsys", "connectivity"],
            expected_transport_id=expected_transport_id,
        )
        if not isinstance(conn_output, str):
            raise ProbeError(PROBE_FAILED)
        reading = parse_connectivity(conn_output)

        proxy: bool | None = None
        try:
            proxy_output = self._read(
                device_id,
                deadline,
                ["shell", "settings", "get", "global", "http_proxy"],
                expected_transport_id=expected_transport_id,
            )
            if isinstance(proxy_output, str):
                val = proxy_output.strip()
                proxy = val not in ("", "null", ":0")
        except ProbeError as exc:
            if exc.code in (USB_DISCONNECTED, ADB_UNAUTHORIZED, TIMEOUT):
                raise
            proxy = None

        return {
            "transport": reading.default_transport,
            "dns_count": len(reading.dns_servers) if reading.dns_servers is not None else None,
            "vpn": reading.vpn,
            "proxy": proxy,
            "private_dns": reading.private_dns_active,
            "internet_status": reading.internet_status,
        }

    def hardware_features(
        self, device_id: str, *, timeout: float, expected_transport_id: str | None = None,
    ) -> dict[str, object]:
        """Прочитать заявленные аппаратные возможности; камера/микрофон/динамики не тестируются."""
        output = self._read(
            device_id,
            monotonic() + timeout,
            ["shell", "pm", "list", "features"],
            expected_transport_id=expected_transport_id,
        )
        if not isinstance(output, str) or not output.strip():
            raise ProbeError(PROBE_FAILED)
        lines = {line.strip() for line in output.splitlines() if line.startswith("feature:")}
        if not lines:
            raise ProbeError(PROBE_FAILED)
        declared = {
            "camera": bool(lines & {
                "feature:android.hardware.camera", "feature:android.hardware.camera.any",
                "feature:android.hardware.camera.front", "feature:android.hardware.camera.external",
            }),
            "microphone": "feature:android.hardware.microphone" in lines,
            "speakers": "feature:android.hardware.audio.output" in lines,
            "wifi": "feature:android.hardware.wifi" in lines,
            "bluetooth": "feature:android.hardware.bluetooth" in lines,
            "touchscreen": "feature:android.hardware.touchscreen" in lines,
        }
        return {"declared": declared}

    def shell(
        self,
        device_id: str,
        args: list[str],
        *,
        timeout: float = 5.0,
        expected_transport_id: str | None = None,
    ) -> str:
        """Выполнить shell-команду через привязанный USB-транспорт."""
        output = self._read(
            device_id,
            monotonic() + timeout,
            ["shell", *args],
            expected_transport_id=expected_transport_id,
        )
        return output if isinstance(output, str) else output.decode("utf-8", errors="replace")

    def check_usb_identity(self, device_id: str, *, timeout: float) -> None:
        deadline = monotonic() + timeout
        transport = self._transport(device_id, deadline).transport_id
        self._check_addressed_serial(device_id, ["-t", str(transport)], deadline)

    def _check_addressed_serial(self, device_id: str, target: list[str], deadline: float) -> None:
        reported = self._adb([*target, "get-serialno"], deadline)
        if str(reported).strip() != device_id:
            raise ProbeError(USB_SESSION_CHANGED)

    def _write_shell(
        self, device_id: str, action: str, args: list[str], *,
        timeout: float, expected_transport_id: str | None, track: bool = True,
    ) -> None:
        deadline = monotonic() + timeout
        transport = self._transport(device_id, deadline).transport_id
        if expected_transport_id is not None and transport != expected_transport_id:
            raise ProbeError(USB_SESSION_CHANGED)
        target = ["-t", str(transport)]
        self._check_addressed_serial(device_id, target, deadline)

        journal = self._input_journal
        if journal is None or not track:
            self._adb([*target, "shell", *args], deadline)
            return
        try:
            journal.require_clear(device_id)
            intent = journal.begin(device_id, action)
        except InputJournalError:
            raise ProbeError("INPUT_OUTCOME_UNKNOWN") from None

        dispatched = False

        def mark_dispatched() -> None:
            nonlocal dispatched
            dispatched = True

        try:
            self._adb([*target, "shell", *args], deadline, before_dispatch=mark_dispatched)
        except ProbeError:
            if dispatched:
                raise ProbeError("INPUT_OUTCOME_UNKNOWN") from None
            try:
                journal.finish(device_id, intent, "not_sent")
            except InputJournalError:
                raise ProbeError("INPUT_OUTCOME_UNKNOWN") from None
            raise
        try:
            journal.finish(device_id, intent, "confirmed")
        except InputJournalError:
            raise ProbeError("INPUT_OUTCOME_UNKNOWN") from None

    def android_display_awake(self, device_id: str, *, timeout: float, expected_transport_id: str) -> bool:
        power = self.shell(
            device_id, ["dumpsys", "power"], timeout=timeout, expected_transport_id=expected_transport_id,
        )
        return re.search(r"(?m)^\s*mWakefulness=Awake\s*$", power) is not None

    def request_keyguard_dismissal(self, device_id: str, *, timeout: float, expected_transport_id: str) -> None:
        """Ask Android to dismiss the keyguard, with Android enforcing any required credentials."""
        self._write_shell(device_id, "dismiss_keyguard", ["wm", "dismiss-keyguard"], timeout=timeout,
                          expected_transport_id=expected_transport_id)

    def open_android_settings(self, device_id: str, *, timeout: float, expected_transport_id: str) -> None:
        self._write_shell(
            device_id, "open_settings",
            ["am", "start", "-W", "-a", "android.settings.SETTINGS", "-p", "com.android.settings"],
            timeout=timeout, expected_transport_id=expected_transport_id, track=False,
        )

    def android_settings_visible(self, device_id: str, *, timeout: float, expected_transport_id: str) -> bool:
        windows = self.shell(
            device_id, ["dumpsys", "window", "displays"],
            timeout=timeout, expected_transport_id=expected_transport_id,
        )
        return any(
            re.search(r"\bcom\.android\.settings/", line) is not None
            for line in windows.splitlines()
            if "mCurrentFocus=" in line
        )

    def input_tap(
        self,
        device_id: str,
        x: int,
        y: int,
        *,
        timeout: float = 8.0,
        expected_transport_id: str | None = None,
    ) -> None:
        """Выполнить нажатие по координатам (x, y)."""
        self._write_shell(
            device_id, "input_tap",
            ["input", "tap", str(x), str(y)],
            timeout=timeout,
            expected_transport_id=expected_transport_id,
        )

    def input_swipe(
        self,
        device_id: str,
        x1: int,
        y1: int,
        x2: int,
        y2: int,
        duration_ms: int = 300,
        *,
        timeout: float = 8.0,
        expected_transport_id: str | None = None,
    ) -> None:
        """Выполнить свайп от (x1, y1) к (x2, y2)."""
        self._write_shell(
            device_id, "input_swipe",
            ["input", "swipe", str(x1), str(y1), str(x2), str(y2), str(duration_ms)],
            timeout=timeout,
            expected_transport_id=expected_transport_id,
        )

    def input_key(
        self,
        device_id: str,
        key: int | str,
        *,
        timeout: float = 8.0,
        expected_transport_id: str | None = None,
    ) -> None:
        """Нажать аппаратную клавишу Android."""
        self._write_shell(
            device_id, "input_key",
            ["input", "keyevent", str(key)],
            timeout=timeout,
            expected_transport_id=expected_transport_id,
        )

    def input_text(
        self,
        device_id: str,
        text: str,
        *,
        timeout: float = 10.0,
        expected_transport_id: str | None = None,
    ) -> None:
        """Ввести строку текста с экранированием символов."""
        escaped = quote(text.replace(" ", "%s"))
        self._write_shell(
            device_id, "input_text",
            ["input", "text", escaped],
            timeout=timeout,
            expected_transport_id=expected_transport_id,
        )

    def launch_app(
        self,
        device_id: str,
        package: str,
        *,
        timeout: float = 8.0,
        expected_transport_id: str | None = None,
    ) -> None:
        """Запустить приложение по имени пакета."""
        if not ANDROID_PACKAGE_ID.fullmatch(package):
            raise ProbeError(PROBE_FAILED)
        self._write_shell(
            device_id, "launch_app",
            ["monkey", "-p", package.strip(), "-c", "android.intent.category.LAUNCHER", "1"],
            timeout=timeout,
            expected_transport_id=expected_transport_id,
        )

    def open_url(
        self,
        device_id: str,
        url: str,
        package: str | None = None,
        *,
        timeout: float = 8.0,
        expected_transport_id: str | None = None,
    ) -> None:
        """Открыть URL в браузере или приложении."""
        cmd = ["am", "start", "-a", "android.intent.action.VIEW", "-d", quote(url)]
        if package:
            if not ANDROID_PACKAGE_ID.fullmatch(package):
                raise ProbeError(PROBE_FAILED)
            cmd.append(package)
        self._write_shell(device_id, "open_url", cmd, timeout=timeout, expected_transport_id=expected_transport_id)

