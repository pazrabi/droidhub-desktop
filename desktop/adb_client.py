"""Клиент ADB для безопасного получения списка устройств без shell/root/connect."""

from __future__ import annotations

import subprocess
import sys
from collections.abc import Sequence
from dataclasses import dataclass, field

from desktop.process_flags import NO_CONSOLE
from desktop.windows_adb import read_local_transport_types

# Запрещенные команды для исключения любых модификаций и вторжений
FORBIDDEN_ADB_COMMANDS = {
    "connect",
    "disconnect",
    "tcpip",
    "shell",
    "root",
    "unroot",
    "remount",
    "reboot",
    "install",
    "uninstall",
    "push",
    "pull",
    "sync",
    "backup",
    "restore",
    "forward",
    "reverse",
}


@dataclass
class DeviceInfo:
    """Структурированная информация о подключенном Android-устройстве."""
    serial: str
    state: str  # 'device', 'unauthorized', 'offline', etc.
    state_display: str
    is_network: bool
    connection_type: str  # 'USB' или 'Сетевое (ADB TCP/IP)'
    is_ready: bool  # True если state == 'device'
    model: str | None = None
    product: str | None = None
    device_code: str | None = None
    transport_id: str | None = None
    usb_info: str | None = None
    extra: dict[str, str] = field(default_factory=dict)
    adb_server_instance: str | None = None

    @property
    def display_name(self) -> str:
        """Понятное имя устройства для интерфейса."""
        if self.model:
            cleaned = self.model.replace("_", " ")
            return f"{cleaned} ({self.serial})"
        if self.device_code:
            return f"{self.device_code} ({self.serial})"
        return self.serial

    @property
    def model_display(self) -> str:
        """Модель без серийника для таблиц."""
        if self.model:
            return self.model.replace("_", " ")
        if self.device_code:
            return self.device_code
        return "Неизвестная модель"


class AdbClientError(Exception):
    """Базовая ошибка клиента ADB."""


def positive_transport_id(device: DeviceInfo) -> str | None:
    """Возвращает строковое представление transport_id, если он валиден и положителен (> 0).

    Игнорирует булевы значения, отрицательные числа, 0 и нечисловые строки.
    """
    tid = getattr(device, "transport_id", None)
    if tid is None or isinstance(tid, bool):
        return None
    try:
        val = int(str(tid).strip())
        if val > 0:
            return str(val)
    except (ValueError, TypeError):
        return None
    return None


def has_transport_conflict(devices: Sequence[DeviceInfo], transport_id: str) -> bool:
    """Detect an ADB transport ID claimed by multiple rows in the same inventory."""
    return sum(device.transport_id == transport_id for device in devices) > 1


def is_network_serial(serial: str) -> bool:
    """Определяет, является ли серийный номер сетевым адресом (host:port или IP:port).

    USB-устройства имеют аппаратные серийные номера без двоеточия (буквенно-цифровые).
    Сетевые устройства содержат двоеточие с номером порта (например 192.168.1.50:5555).
    """
    if not serial or not isinstance(serial, str):
        return False
    # Проверка на host:port или IP:port
    if ":" in serial:
        host, _, port = serial.rpartition(":")
        if port.isdigit() and host:
            return True
    return False


def map_state_to_russian(state: str) -> str:
    """Преобразует статус ADB в понятную надпись на русском языке."""
    normalized = state.lower().strip()
    if normalized == "device":
        return "Готов к работе"
    if normalized == "unauthorized":
        return "Не авторизован (разрешите на телефоне)"
    if normalized == "offline":
        return "Офлайн (нет ответа)"
    if normalized == "authorizing":
        return "Авторизация..."
    if normalized == "connecting":
        return "Подключение..."
    if "no permissions" in normalized:
        return "Нет прав доступа USB (udev/права)"
    if normalized == "recovery":
        return "Режим восстановления (Recovery)"
    if normalized == "bootloader":
        return "Загрузчик (Bootloader)"
    if normalized == "sideload":
        return "Режим Sideload"
    return f"Статус: {state}"


def parse_adb_devices_output(output: str) -> list[DeviceInfo]:
    """Парсит вывод команды `adb devices -l`.

    Корректно обрабатывает:
    - Заголовок 'List of devices attached' (строки до него игнорируются)
    - Сообщения запуска демона (* daemon not running...) и предупреждения о несоответствии версий
    - Устройства со статусами device, unauthorized, offline, no permissions
    - Ключи usb:, product:, model:, device:, transport_id:
    """
    devices: list[DeviceInfo] = []
    lines = output.splitlines()

    header_found = False
    for line in lines:
        line = line.strip()
        if not line:
            continue

        # Игнорируем любые сообщения и предупреждения до заголовка
        if not header_found:
            if line.startswith("List of devices attached"):
                header_found = True
            continue

        # Пропуск строк демона после заголовка (если возникнут)
        if line.startswith("*"):
            continue

        parts = line.split()
        if len(parts) < 2:
            continue

        serial = parts[0]
        # Проверка на наличие "no permissions"
        raw_state = parts[1]
        kv_start_index = 2

        if raw_state == "no" and len(parts) > 2 and parts[2].startswith("permissions"):
            raw_state = "no permissions"
            # Найти, где начинаются ключ:значение (обычно transport_id:)
            for idx, p in enumerate(parts[3:], start=3):
                if ":" in p and any(p.startswith(k) for k in ("product:", "model:", "device:", "transport_id:", "usb:")):
                    kv_start_index = idx
                    break
            else:
                kv_start_index = len(parts)

        # Парсинг свойств key:value
        attrs: dict[str, str] = {}
        for token in parts[kv_start_index:]:
            if ":" in token:
                k, _, v = token.partition(":")
                attrs[k] = v

        is_net = is_network_serial(serial)
        conn_type = "Сетевое (ADB TCP/IP)" if is_net else "USB"
        state_display = map_state_to_russian(raw_state)
        is_ready = (raw_state.lower() == "device")

        devices.append(
            DeviceInfo(
                serial=serial,
                state=raw_state,
                state_display=state_display,
                is_network=is_net,
                connection_type=conn_type,
                is_ready=is_ready,
                model=attrs.get("model"),
                product=attrs.get("product"),
                device_code=attrs.get("device"),
                transport_id=attrs.get("transport_id"),
                usb_info=attrs.get("usb"),
                extra=attrs,
            )
        )

    return devices


def apply_windows_usb_enrichment(
    devices: list[DeviceInfo],
    transport_types: dict[tuple[str, str], str],
) -> None:
    """Уточняет тип подключения устройств на основе типизированного снимка ADB.

    На Windows ``adb devices -l`` не всегда печатает ``usb:<путь>``.
    Снимок ``host:track-devices-proto-text`` содержит точный ``connection_type``
    (USB или SOCKET) для каждого транспорта; применяем его к готовому списку.

    Сопоставление строго по паре (serial, transport_id) — изменение одного из
    полей означает другой транспорт и расхождение игнорируется.
    """
    for device in devices:
        if device.transport_id is None:
            continue
        transport_type = transport_types.get((device.serial, device.transport_id))
        if transport_type == "USB" and not device.is_network and not device.usb_info:
            device.usb_info = f"transport:{device.transport_id}"
        elif transport_type == "SOCKET":
            device.usb_info = None
            device.is_network = True
            device.connection_type = "Сетевое (ADB TCP/IP)"


class AdbClient:
    """Безопасный клиент для взаимодействия с локальным сервером ADB."""

    def __init__(self, adb_path: str = "adb") -> None:
        self.adb_path = adb_path

    def _execute(self, args: list[str], timeout: float = 10.0) -> str:
        """Безопасно запускает команду ADB списком аргументов без shell=True."""
        # Защита от недопустимых команд
        for arg in args:
            if arg.lower() in FORBIDDEN_ADB_COMMANDS:
                raise AdbClientError(
                    f"Команда '{arg}' запрещена из соображений безопасности. "
                    "Разрешены только безопасные команды просмотра устройств."
                )

        cmd = [self.adb_path, *args]
        try:
            proc = subprocess.run(
                cmd,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=timeout,
                shell=False,
                check=False,
                **NO_CONSOLE,
            )
            if proc.returncode != 0:
                err_msg = (proc.stderr or proc.stdout or "").strip()
                raise AdbClientError(
                    f"ADB вернул код ошибки {proc.returncode}: {err_msg}"
                )
            return proc.stdout or ""
        except FileNotFoundError as exc:
            raise AdbClientError(
                f"Исполняемый файл ADB не найден по пути: {self.adb_path}"
            ) from exc
        except subprocess.TimeoutExpired as exc:
            raise AdbClientError(
                f"Превышено время ожидания ответа от ADB ({timeout} с)."
            ) from exc

    def list_devices(self) -> list[DeviceInfo]:
        """Возвращает список подключенных устройств с полной информацией."""
        raw_output = self._execute(["devices", "-l"], timeout=8.0)
        devices = parse_adb_devices_output(raw_output)
        if sys.platform == "win32" and any(
            not device.usb_info and not device.is_network for device in devices
        ):
            transport_types = read_local_transport_types()
            apply_windows_usb_enrichment(devices, transport_types)
        return devices

    def start_server(self) -> bool:
        """Запускает ADB-сервер при необходимости."""
        try:
            self._execute(["start-server"], timeout=10.0)
            return True
        except AdbClientError:
            return False

    def get_version(self) -> str:
        """Возвращает информацию о версии ADB."""
        return self._execute(["version"], timeout=3.0).strip()
