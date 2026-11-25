"""Публикация присутствия USB из сохранённых привязок DroidHub."""

from __future__ import annotations

import argparse
from collections.abc import Callable
import os
from threading import Event

from desktop.adb_client import AdbClient, AdbClientError
from desktop.binaries import find_adb
from desktop.device_links import DeviceLinkError, LinkRegistry
from desktop.hub_client import HubClient, HubClientError
from desktop.link_storage import get_storage_path
from desktop.usb_battery import USBBatteryError, read_usb_battery
from desktop.usb_presence import ready_linked_hub_ids
from desktop.usb_presence_client import (
    USBPresenceAuthError,
    USBPresenceClient,
    USBPresenceClientError,
    USBPresenceConflictError,
    USBPresenceNetworkError,
    USBPresenceNotFoundError,
)
from desktop.usb_screen import (
    USBScreenError,
    capture_usb_screen,
    key_usb_screen,
    open_app_usb_screen,
    open_url_usb_screen,
    swipe_usb_screen,
    tap_usb_screen,
    type_text_usb_screen,
)

STATUS_REGISTRY_ERROR = "Не удалось прочитать реестр привязок"
STATUS_ADB_ERROR = "Не удалось прочитать список USB"
STATUS_AUTH_ERROR = "Сервер отклонил токен USB-моста"
STATUS_NETWORK_ERROR = "Нет связи с сервером DroidHub. Повторное подключение…"
STATUS_NOT_FOUND_ERROR = "USB-мост недоступен на этом сервере"
STATUS_CONFLICT_ERROR = "Сессия USB-моста сменилась. Повторное подключение…"
STATUS_GENERIC_ERROR = "Не удалось передать USB-статус"


def _status_from_client_error(exc: USBPresenceClientError) -> str:
    if isinstance(exc, USBPresenceAuthError):
        return STATUS_AUTH_ERROR
    if isinstance(exc, USBPresenceNetworkError):
        return STATUS_NETWORK_ERROR
    if isinstance(exc, USBPresenceNotFoundError):
        return STATUS_NOT_FOUND_ERROR
    if isinstance(exc, USBPresenceConflictError):
        return STATUS_CONFLICT_ERROR
    return STATUS_GENERIC_ERROR


def publish_presence(
    client: USBPresenceClient,
    adb: AdbClient,
    registry: LinkRegistry,
    stop: Event,
    *,
    interval: float = 3.0,
    notify: Callable[[str], None] = print,
    read_battery: bool = False,
    control_screen: bool = False,
) -> None:
    """Обновляет полный снимок. При сбое чтения освобождает записи сессии."""
    session_id = None
    status = None
    capabilities = {}
    if control_screen:
        capabilities["control_screen"] = True
    if read_battery:
        capabilities["read_battery"] = True
    try:
        while not stop.is_set():
            failure = None
            try:
                registry.load()
                device_ids = ready_linked_hub_ids(registry, adb.list_devices())
            except AdbClientError:
                failure = STATUS_ADB_ERROR
            except DeviceLinkError:
                failure = STATUS_REGISTRY_ERROR
            except (OSError, UnicodeError):
                failure = "Не удалось прочитать список USB или реестр привязок"
            else:
                try:
                    if stop.is_set():
                        break
                    if session_id is None:
                        session_id = client.open_session()
                    client.publish_snapshot(session_id, device_ids, **capabilities)
                    if read_battery and not stop.is_set():
                        _serve_battery(client, session_id, adb, registry)
                    if control_screen and not stop.is_set():
                        _serve_screen(client, session_id, adb, registry, stop)
                except USBPresenceClientError as exc:
                    failure = _status_from_client_error(exc)
            if failure is None:
                next_status = f"USB-устройств передано: {len(device_ids)}"
            else:
                if session_id is not None:
                    _close_session(client, session_id)
                    session_id = None
                next_status = failure
            if status != next_status:
                notify(next_status)
                status = next_status
            stop.wait(interval)
    finally:
        if session_id is not None:
            _close_session(client, session_id)


def _close_session(client: USBPresenceClient, session_id: str) -> None:
    try:
        client.close_session(session_id)
    except USBPresenceClientError:
        pass  # При потере связи сессия истечёт на сервере.


def _serve_battery(client: USBPresenceClient, session_id: str, adb: AdbClient, registry: LinkRegistry) -> None:
    job = client.poll_battery(session_id)
    if job is None:
        return
    request_id, device_id = job
    try:
        output = read_usb_battery(adb, registry, device_id)
    except USBBatteryError:
        output = None
    try:
        client.complete_battery(session_id, request_id, output)
    except USBPresenceConflictError:
        pass  # Запрос мог истечь, пока выполнялся локальный ADB.


def main() -> int:
    parser = argparse.ArgumentParser(description="Публикация статусов USB в DroidHub")
    parser.add_argument("url", help="HTTPS URL сервера DroidHub")
    parser.add_argument("--read-battery", action="store_true", help="Разрешить чтение заряда через USB")
    parser.add_argument("--control-screen", action="store_true", help="Разрешить снимки экрана и нажатия через USB")
    args = parser.parse_args()
    token = os.environ.pop("DROIDHUB_USB_BRIDGE_TOKEN", "")
    if not token:
        parser.error("Задайте DROIDHUB_USB_BRIDGE_TOKEN")

    adb = find_adb()
    if not adb.path:
        parser.error("ADB не найден. Задайте DROIDHUB_ADB_PATH")

    try:
        client = USBPresenceClient(args.url, token, timeout=3.0)
        registry = LinkRegistry(get_storage_path(HubClient.devices_url_for(args.url)))
    except (DeviceLinkError, HubClientError, USBPresenceClientError, ValueError):
        parser.error("Проверьте HTTPS URL и токен USB-моста")

    try:
        publish_presence(
            client, AdbClient(adb.path), registry, Event(),
            read_battery=args.read_battery, control_screen=args.control_screen,
        )
    except KeyboardInterrupt:
        pass
    return 0


def _serve_screen(
    client: USBPresenceClient, session_id: str, adb: AdbClient, registry: LinkRegistry, stop: Event,
) -> None:
    job = client.poll_screen(session_id)
    if job is None or stop.is_set():
        return
    try:
        op = job["operation"]
        if op == "screenshot":
            output = capture_usb_screen(adb, registry, job["device_id"])
        elif op == "tap":
            tap_usb_screen(adb, registry, job["device_id"], job["x"], job["y"])
            output = b""
        elif op == "swipe":
            swipe_usb_screen(
                adb, registry, job["device_id"],
                job["x1"], job["y1"], job["x2"], job["y2"],
                duration_ms=job.get("duration_ms", 300),
            )
            output = b""
        elif op == "key":
            key_usb_screen(adb, registry, job["device_id"], job["key"])
            output = b""
        elif op == "type_text":
            type_text_usb_screen(adb, registry, job["device_id"], job["text"])
            output = b""
        elif op == "open_url":
            open_url_usb_screen(
                adb, registry, job["device_id"], job["url"],
                package=job.get("package", ""),
                user_id=job.get("user_id", 0),
            )
            output = b""
        elif op == "open_app":
            open_app_usb_screen(adb, registry, job["device_id"], job["package"])
            output = b""
        else:
            output = None
    except USBScreenError:
        output = None
    try:
        client.complete_screen(session_id, job["request_id"], output)
    except USBPresenceConflictError:
        pass  # Просроченное нажатие не переигрывается.


if __name__ == "__main__":
    raise SystemExit(main())
