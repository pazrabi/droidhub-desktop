"""Проверка одного HTTPS-запроса с выбранного USB-телефона."""

from __future__ import annotations

from dataclasses import dataclass, field
from datetime import datetime, timedelta
from http.client import HTTPSConnection, HTTPException
from ipaddress import ip_address
import json
import re
from shlex import quote
import ssl
import subprocess
from threading import Event
from time import monotonic
from urllib.parse import urlsplit

from desktop.adb_client import AdbClient, AdbClientError
from desktop.process_flags import NO_CONSOLE
from desktop.usb_proxy import DNS_LABEL, USBProxyError, _target

_TOKEN = re.compile(r"[0-9a-f]{48}")
_MAX_RESPONSE = 4096
_SCOPE = "one_time_https_request"


class RouteCheckError(ValueError):
    """Ошибка проверки, пригодная для показа без служебных URL."""


@dataclass(frozen=True)
class RouteTicket:
    host: str
    port: int
    probe_id: str = field(repr=False)
    status_key: str = field(repr=False)

    @property
    def browser_url(self) -> str:
        host = f"[{self.host}]" if ":" in self.host else self.host
        authority = host if self.port == 443 else f"{host}:{self.port}"
        return f"https://{authority}/probe/{self.probe_id}"


@dataclass(frozen=True)
class RouteCheckResult:
    serial: str
    message: str
    source_ip: str | None = None
    observed_at: datetime | None = None


def parse_route_ticket(text: str) -> RouteTicket:
    """Разбирает HTTPS-билет без передачи ключа результата браузеру."""
    error = "Вставьте одноразовый HTTPS-билет, выданный точкой проверки."
    value = text.strip()
    if len(value) > 512 or not value.isascii() or any(ord(char) < 33 for char in value):
        raise RouteCheckError(error)
    try:
        url = urlsplit(value)
        host = url.hostname
        port = url.port if url.port is not None else 443
    except ValueError:
        raise RouteCheckError(error) from None
    probe = url.path.removeprefix("/probe/")
    if (
        url.scheme != "https" or not host or not port or "@" in url.netloc or url.netloc.endswith(":")
        or "?" in value or not url.path.startswith("/probe/")
        or not _TOKEN.fullmatch(probe) or not _TOKEN.fullmatch(url.fragment)
        or probe == url.fragment
    ):
        raise RouteCheckError(error)
    if "%" in host or (
        url.netloc.startswith("[") and re.fullmatch(r"\[[0-9A-Fa-f:.]+\](?::[0-9]{1,5})?", url.netloc) is None
    ):
        raise RouteCheckError(error)
    try:
        host = str(ip_address(host))
    except ValueError:
        if len(host) > 253 or not all(DNS_LABEL.fullmatch(label) for label in host.split(".")):
            raise RouteCheckError(error) from None
    return RouteTicket(host, port, probe, url.fragment)


def _read_status(
    ticket: RouteTicket, method: str, context: ssl.SSLContext, deadline: float,
) -> dict:
    remaining = deadline - monotonic()
    if remaining <= 0:
        raise RouteCheckError("Точка не подтвердила запрос за отведённое время.")
    connection = HTTPSConnection(ticket.host, ticket.port, timeout=min(4, remaining), context=context)
    try:
        connection.request(method, f"/result/{ticket.status_key}", headers={"Accept": "application/json"})
        with connection.getresponse() as response:
            if method == "POST" and response.status == 409:
                raise RouteCheckError("Билет уже использован. Создайте новую проверку.")
            if response.status == 404:
                raise RouteCheckError("Точка не приняла билет. Проверьте срок и создайте новый.")
            if response.status != 200 or response.headers.get_content_type() != "application/json":
                raise RouteCheckError("Точка проверки вернула неподдерживаемый ответ.")
            raw = bytearray()
            while len(raw) <= _MAX_RESPONSE and monotonic() < deadline:
                chunk = response.read1(_MAX_RESPONSE + 1 - len(raw))
                if not chunk:
                    break
                raw.extend(chunk)
    except (OSError, HTTPException):
        raise RouteCheckError("Не удалось связаться с HTTPS-точкой или подтвердить её сертификат.") from None
    finally:
        connection.close()
    if len(raw) > _MAX_RESPONSE or monotonic() >= deadline:
        raise RouteCheckError("Ответ HTTPS-точки не получен вовремя или превышает допустимый размер.")
    try:
        data = json.loads(raw)
    except (ValueError, RecursionError):
        raise RouteCheckError("Точка проверки вернула повреждённый ответ.") from None
    if (
        not isinstance(data, dict) or data.get("probe") != ticket.probe_id
        or data.get("state") not in ("pending", "observed", "expired")
    ):
        raise RouteCheckError("Точка вернула ответ для другой или неизвестной проверки.")
    return data


def _launch_browser(adb: AdbClient, transport: str, url: str, timeout: float) -> None:
    if timeout <= 0:
        raise RouteCheckError("Время проверки истекло до запуска браузера.")
    try:
        result = subprocess.run(
            [
                adb.adb_path, "-t", transport, "shell", "am", "start", "-W",
                "-a", "android.intent.action.VIEW", "-c", "android.intent.category.BROWSABLE",
                "-d", quote(url),
            ],
            capture_output=True, timeout=min(8, timeout), **NO_CONSOLE,
        )
    except (OSError, subprocess.TimeoutExpired):
        raise RouteCheckError("ADB не подтвердил запуск браузера Android.") from None
    if (
        result.returncode != 0 or len(result.stdout) > 16_384
        or b"Status: ok" not in result.stdout.splitlines()
    ):
        raise RouteCheckError("Android не подтвердил запуск браузера.")


def _observed_route(serial: str, data: dict) -> RouteCheckResult:
    message = "Точка вернула неполное подтверждение запроса."
    if data.get("scope") != _SCOPE:
        raise RouteCheckError(message)
    source_ip = data.get("source_ip")
    observed_at = data.get("observed_at")
    if not isinstance(source_ip, str) or "%" in source_ip or not isinstance(observed_at, str):
        raise RouteCheckError(message)
    try:
        address = str(ip_address(source_ip))
        timestamp = datetime.fromisoformat(observed_at)
        if timestamp.utcoffset() != timedelta(0):
            raise ValueError
    except ValueError:
        raise RouteCheckError(message) from None
    return RouteCheckResult(serial, "HTTPS-запрос подтверждён.", address, timestamp)


def verify_android_route(
    adb: AdbClient, serial: str, value: str, *, cancelled: Event,
    ssl_context: ssl.SSLContext | None = None, timeout: float = 90.0,
) -> RouteCheckResult:
    """Запускает браузер через текущий transport_id и сверяет свидетельство точки."""
    deadline = monotonic() + timeout
    try:
        ticket = parse_route_ticket(value)
        if cancelled.is_set():
            return RouteCheckResult(serial, "Проверка отменена.")
        transport = _target(adb.list_devices(), serial)
        context = ssl_context or ssl.create_default_context()
        if _read_status(ticket, "POST", context, deadline)["state"] != "pending":
            raise RouteCheckError("Билет больше не ожидает нового запроса.")
        if _target(adb.list_devices(), serial) != transport:
            raise RouteCheckError("USB-подключение изменилось до открытия браузера.")
        if cancelled.is_set():
            return RouteCheckResult(serial, "Проверка отменена.")
        _launch_browser(adb, transport, ticket.browser_url, deadline - monotonic())

        while not cancelled.is_set() and monotonic() < deadline:
            status = _read_status(ticket, "GET", context, deadline)
            if cancelled.is_set():
                break
            if status["state"] == "expired":
                raise RouteCheckError("Время проверки истекло. HTTPS-запрос с телефона не подтверждён.")
            if status["state"] == "observed":
                if _target(adb.list_devices(), serial) != transport:
                    raise RouteCheckError("USB-подключение изменилось. Повторите проверку с новым билетом.")
                if cancelled.is_set():
                    break
                return _observed_route(serial, status)
            cancelled.wait(max(0, min(0.5, deadline - monotonic())))
    except (RouteCheckError, USBProxyError) as exc:
        if not cancelled.is_set():
            return RouteCheckResult(serial, str(exc))
    except (AdbClientError, OSError):
        if not cancelled.is_set():
            return RouteCheckResult(serial, "Не удалось подтвердить USB-подключение или подключиться к HTTPS-точке.")
    if cancelled.is_set():
        return RouteCheckResult(serial, "Проверка отменена.")
    return RouteCheckResult(serial, "Исходящий IP не подтверждён. Точка не получила запрос вовремя.")
