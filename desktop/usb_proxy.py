"""Настройка системного HTTP-прокси через локальный USB ADB."""

from __future__ import annotations

from collections.abc import Callable, Sequence
from dataclasses import dataclass
from ipaddress import IPv4Address
import re
import subprocess

from desktop.adb_client import AdbClient, AdbClientError, DeviceInfo, has_transport_conflict
from desktop.adb_server_instance import local_adb_server_instance
from desktop.link_service import is_valid_usb_device
from desktop.process_flags import NO_CONSOLE


UNSET_PROXY = {"", "null", ":0"}
DNS_LABEL = re.compile(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?")


class USBProxyError(Exception):
    """Пользовательское сообщение об ошибке настройки прокси."""


@dataclass(frozen=True)
class ProxyResult:
    serial: str
    ok: bool
    message: str


def validate_proxy_endpoint(endpoint: str | None) -> bool:
    if not isinstance(endpoint, str) or not endpoint or len(endpoint) > 259:
        return False
    host, _, port = endpoint.rpartition(":")
    if not host or len(host) > 253 or not re.fullmatch(r"[1-9][0-9]{0,4}", port):
        return False
    if int(port) > 65535:
        return False
    if re.fullmatch(r"[0-9.]+", host):
        try:
            IPv4Address(host)
        except ValueError:
            return False
        return True
    labels = host.split(".")
    return not labels[-1].isdigit() and all(DNS_LABEL.fullmatch(label) for label in labels)


def _target(devices: Sequence[DeviceInfo], serial: str) -> str:
    matches = [device for device in devices if device.serial == serial]
    if len(matches) != 1 or not is_valid_usb_device(matches[0]):
        raise USBProxyError("Телефон должен быть доступен по USB и авторизован в ADB.")
    transport = matches[0].transport_id
    if (
        not transport or not re.fullmatch(r"[1-9][0-9]{0,19}", transport)
        or has_transport_conflict(devices, transport)
    ):
        raise USBProxyError("Не удалось однозначно определить USB-подключение в ADB.")
    return transport


def _check_proxy_server(instance: str | None) -> None:
    if local_adb_server_instance() != instance:
        raise USBProxyError("Экземпляр ADB изменился. Перечитайте настройки телефона.")


def _capture_proxy_inventory(adb: AdbClient) -> tuple[list[DeviceInfo], str | None]:
    before = local_adb_server_instance()
    devices = adb.list_devices()
    instance = local_adb_server_instance()
    if before is None and instance is not None:
        # Listing can start the local ADB server.
        devices = adb.list_devices()
        _check_proxy_server(instance)
    elif before != instance:
        raise USBProxyError("Экземпляр ADB изменился. Перечитайте настройки телефона.")
    return devices, instance


def _setting(adb: AdbClient, transport: str, key: str, value: str | None = None) -> str:
    command = [adb.adb_path, "-t", transport, "shell", "settings"]
    if value is None:
        command += ["get", "global", key]
    else:
        command += ["put", "global", key, value]
    try:
        result = subprocess.run(command, capture_output=True, timeout=5, **NO_CONSOLE)
    except subprocess.TimeoutExpired:
        raise USBProxyError("Телефон не ответил на запрос к настройкам Android.") from None
    except OSError:
        raise USBProxyError("Не удалось запустить ADB.") from None
    if result.returncode != 0:
        raise USBProxyError("Android отклонил запрос к настройкам прокси.")
    if len(result.stdout) > 16 * 1024:
        raise USBProxyError("ADB вернул слишком длинный ответ.")
    return result.stdout.decode("utf-8", errors="replace").strip()


def _device_action(setting: Callable[..., str], action: str, endpoint: str | None) -> str:
    pac = setting("global_http_proxy_pac")
    if pac not in UNSET_PROXY:
        if action == "read":
            return "Настроен PAC-прокси."
        raise USBProxyError("На телефоне настроен PAC-прокси. Сначала снимите эту настройку в Android.")

    current = setting("http_proxy")
    if current in UNSET_PROXY:
        host = setting("global_http_proxy_host")
        if host not in UNSET_PROXY:
            if action != "read":
                raise USBProxyError("Прокси задан другой настройкой Android. Измените её на телефоне.")
            port = setting("global_http_proxy_port")
            configured = f"{host}:{port}"
            return configured if validate_proxy_endpoint(configured) else "Прокси задан в Android."

    if action == "read":
        if current in UNSET_PROXY:
            return "Глобальный прокси не задан."
        return current if validate_proxy_endpoint(current) else "Прокси задан в Android."

    desired = endpoint if action == "apply" else ":0"
    assert desired is not None
    setting("http_proxy", desired)
    if setting("http_proxy") != desired:
        raise USBProxyError("Android не подтвердил запись. Обновите состояние телефона.")
    return f"Сохранено {desired}" if action == "apply" else "Глобальный прокси сброшен."


def run_proxy_action(
    adb: AdbClient,
    serials: Sequence[str],
    action: str,
    endpoint: str | None = None,
) -> list[ProxyResult]:
    """Применяет действие к каждому выбранному подтверждённому USB-подключению."""
    unique = list(dict.fromkeys(serials))
    if not unique:
        return []
    if action not in {"read", "apply", "clear"}:
        return [ProxyResult(serial, False, "Неизвестное действие.") for serial in unique]
    if action == "apply" and not validate_proxy_endpoint(endpoint):
        return [ProxyResult(serial, False, "Введите HTTP-прокси в формате host:port.") for serial in unique]

    try:
        devices, instance = _capture_proxy_inventory(adb)
    except USBProxyError as exc:
        return [ProxyResult(serial, False, str(exc)) for serial in unique]
    except (AdbClientError, OSError):
        return [ProxyResult(serial, False, "Не удалось получить список USB-телефонов.") for serial in unique]

    results = []
    for serial in unique:
        try:
            transport = _target(devices, serial)
            if action != "read" and _target(adb.list_devices(), serial) != transport:
                raise USBProxyError("USB-подключение изменилось. Повторите действие.")

            def setting(key: str, value: str | None = None) -> str:
                _check_proxy_server(instance)
                result = _setting(adb, transport, key, value)
                _check_proxy_server(instance)
                return result

            message = _device_action(setting, action, endpoint)
            results.append(ProxyResult(serial, True, message))
        except USBProxyError as exc:
            results.append(ProxyResult(serial, False, str(exc)))
        except (AdbClientError, OSError):
            results.append(ProxyResult(serial, False, "Не удалось перепроверить USB-подключение."))
    return results
