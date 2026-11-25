"""Локальная диагностика списка устройств ADB."""

from __future__ import annotations

import argparse
from collections import Counter
from collections.abc import Sequence
from dataclasses import asdict, dataclass
import json

from desktop.adb_client import AdbClient, AdbClientError, DeviceInfo, is_network_serial
from desktop.binaries import find_adb
from desktop.device_links import DeviceLinkValidationError, validate_identifier
from desktop.link_service import is_valid_usb_device


@dataclass(frozen=True)
class UsbDiagnosticsResult:
    status: str
    ready_count: int = 0
    unauthorized_count: int = 0
    offline_count: int = 0
    ambiguous_count: int = 0


def summarize_usb_devices(devices: Sequence[DeviceInfo]) -> UsbDiagnosticsResult:
    if not devices:
        return UsbDiagnosticsResult("empty_list")

    by_serial = Counter(device.serial for device in devices)
    states: Counter[str] = Counter()
    for device in devices:
        serial = device.serial
        if device.is_network or is_network_serial(serial) or serial.startswith("emulator-"):
            continue
        try:
            validate_identifier(serial, name="serial")
        except DeviceLinkValidationError:
            states["ambiguous"] += 1
            continue
        if by_serial[serial] > 1:
            states["ambiguous"] += 1
        elif is_valid_usb_device(device):
            states["ready"] += 1
        elif device.state.lower() in ("unauthorized", "offline"):
            states[device.state.lower()] += 1

    return UsbDiagnosticsResult(
        "ok", states["ready"], states["unauthorized"], states["offline"], states["ambiguous"],
    )


def run_usb_diagnostics(adb_path: str | None = None) -> UsbDiagnosticsResult:
    adb = find_adb(custom_path=adb_path)
    if not adb.found or not adb.path:
        return UsbDiagnosticsResult("adb_missing")
    try:
        devices = AdbClient(adb.path).list_devices()
    except (AdbClientError, OSError):
        return UsbDiagnosticsResult("adb_error")
    return summarize_usb_devices(devices)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Диагностика локального USB-подключения Android")
    parser.add_argument("--adb-path", help="Путь к исполняемому файлу ADB")
    parser.add_argument("--json", action="store_true", help="Отчёт в формате JSON")
    args = parser.parse_args(argv)
    result = run_usb_diagnostics(args.adb_path)

    if args.json:
        print(json.dumps(asdict(result)))
    else:
        message = {
            "adb_missing": "ADB не найден. Укажите путь к нему через --adb-path.",
            "adb_error": "Не удалось получить список устройств от ADB.",
            "empty_list": "Список ADB пуст. По нему нельзя определить, есть ли проблема с кабелем.",
            "ok": "Список устройств ADB получен.",
        }[result.status]
        print(message)
        if result.status == "ok":
            print(f"Готовые USB-устройства — {result.ready_count}")
            print(f"Ожидают авторизации — {result.unauthorized_count}")
            print(f"Офлайн — {result.offline_count}")
            print(f"Записи с некорректным или повторяющимся идентификатором — {result.ambiguous_count}")
    return int(result.status in {"adb_missing", "adb_error"})


if __name__ == "__main__":
    raise SystemExit(main())
