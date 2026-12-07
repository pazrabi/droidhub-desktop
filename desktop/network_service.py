"""Универсальный сетевой сервис DroidHub: каскады, пробивка IP/страны, диагностика и pre-flight для сценариев."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timezone
import json
from pathlib import Path
import re
from shlex import quote
import socket
import subprocess
from time import monotonic, sleep
from urllib.error import URLError
from urllib.request import ProxyHandler, Request, build_opener, urlopen

from desktop.adb_client import AdbClient, AdbClientError
from desktop.android_network import inspect_android_network
from desktop.device_input import DeviceInputBusyError, claim_device_input
from desktop.input_journal import InputJournalError
from desktop.link_storage import get_default_storage_dir
from desktop.network_store import (
    CascadeProfile,
    NetworkStore,
    PhoneExitState,
    PhoneNetworkBinding,
)
from desktop.process_flags import NO_CONSOLE
from desktop.usb_proxy import (
    USBProxyError, _capture_proxy_inventory, _check_proxy_server, _setting, _target, validate_proxy_endpoint,
)

V2BOX_PACKAGE = "dev.hexasoftware.v2box"
_GEO_ENDPOINTS = (
    ("https://ipinfo.io/json", "ipinfo"),
    ("http://ip-api.com/json/?fields=status,country,countryCode,city,isp,query", "ip-api"),
    ("https://api.country.is", "country-is"),
)


@dataclass(frozen=True)
class NodeHealth:
    label: str
    host: str
    port: int
    ok: bool
    latency_ms: int | None = None
    error: str = ""


@dataclass(frozen=True)
class CascadeHealthReport:
    cascade_id: str
    entry: NodeHealth | None
    exit_node: NodeHealth | None

    @property
    def ok(self) -> bool:
        checks = [item for item in (self.entry, self.exit_node) if item is not None]
        return bool(checks) and all(item.ok for item in checks)


@dataclass(frozen=True)
class DiagnosticStep:
    id: str
    title: str
    status: str  # ok | warn | error
    detail: str
    fix_id: str = ""
    fix_label: str = ""


@dataclass(frozen=True)
class DiagnosticReport:
    serial: str
    ok: bool
    steps: tuple[DiagnosticStep, ...]
    exit_state: PhoneExitState | None = None


@dataclass(frozen=True)
class PreflightNetworkVerdict:
    ok: bool
    reason: str
    serial: str
    expected_country: str
    exit_ip: str = ""
    country_code: str = ""
    probe_method: str = ""


def check_tcp_endpoint(label: str, host: str, port: int, timeout: float = 3.0) -> NodeHealth:
    """Проверяет TCP-доступность узла (моста или выходного сервера) с замером задержки."""
    host = host.strip()
    if not host or port <= 0 or port > 65535:
        return NodeHealth(label, host, port, False, error="Не задан адрес или порт.")
    started = monotonic()
    try:
        with socket.create_connection((host, port), timeout=timeout):
            elapsed = max(1, int((monotonic() - started) * 1000))
            return NodeHealth(label, host, port, True, latency_ms=elapsed)
    except OSError as exc:
        return NodeHealth(label, host, port, False, error=str(exc) or "Нет TCP-ответа.")


def check_cascade_health(cascade: CascadeProfile, timeout: float = 3.0) -> CascadeHealthReport:
    """Проверяет доступность входного моста и выходного сервера каскада."""
    entry = (
        check_tcp_endpoint("Мост (Entry)", cascade.entry_host, cascade.entry_port, timeout=timeout)
        if cascade.entry_host else None
    )
    exit_node = (
        check_tcp_endpoint("Выход (Exit)", cascade.exit_host, cascade.exit_port, timeout=timeout)
        if cascade.exit_host else None
    )
    return CascadeHealthReport(cascade.id, entry, exit_node)


def resolve_expected_country(binding: PhoneNetworkBinding | None, cascade: CascadeProfile | None) -> str:
    if binding and binding.expected_country:
        return binding.expected_country.strip().upper()
    if cascade and cascade.expected_country:
        return cascade.expected_country.strip().upper()
    return ""


def country_matches(actual: str, expected: str) -> bool:
    """Проверяет соответствие фактической страны (ISO-2) требованию."""
    req = expected.strip().upper()
    if not req:
        return True
    code = actual.strip().upper()
    if not code:
        return False
    if req == "ANY_FOREIGN":
        return code != "RU"
    if req.startswith("!"):
        return code != req[1:]
    allowed = {part.strip() for part in req.split(",") if part.strip()}
    return code in allowed


def _parse_geo_payload(raw: str, kind: str) -> tuple[str, str, str, str, str] | None:
    """Возвращает (ip, country_code, country_name, city, isp) или None."""
    try:
        data = json.loads(raw)
    except (ValueError, TypeError):
        return None
    if not isinstance(data, dict):
        return None
    if kind == "ipinfo":
        ip = str(data.get("ip") or "").strip()
        cc = str(data.get("country") or "").strip().upper()
        city = str(data.get("city") or "").strip()
        isp = str(data.get("org") or "").strip()
        return (ip, cc, cc, city, isp) if ip else None
    if kind == "ip-api":
        if data.get("status") != "success":
            return None
        ip = str(data.get("query") or "").strip()
        cc = str(data.get("countryCode") or "").strip().upper()
        cname = str(data.get("country") or cc).strip()
        city = str(data.get("city") or "").strip()
        isp = str(data.get("isp") or "").strip()
        return (ip, cc, cname, city, isp) if ip else None
    if kind == "country-is":
        ip = str(data.get("ip") or "").strip()
        cc = str(data.get("country") or "").strip().upper()
        return (ip, cc, cc, "", "") if ip else None
    return None


def _adb_shell(adb: AdbClient, transport: str, *args: str, timeout: float = 7.0) -> tuple[int, str]:
    try:
        proc = subprocess.run(
            [adb.adb_path, "-t", transport, "shell", *args],
            capture_output=True,
            timeout=timeout,
            **NO_CONSOLE,
        )
    except (OSError, subprocess.TimeoutExpired):
        return 1, ""
    return proc.returncode, proc.stdout.decode("utf-8", errors="replace").strip()


def _probe_geo_on_device(adb: AdbClient, transport: str) -> tuple[tuple[str, str, str, str, str], str] | None:
    """Пробует получить внешний IP и страну с телефона (через curl или toybox nc)."""
    for url, kind in _GEO_ENDPOINTS:
        rc, out = _adb_shell(adb, transport, "curl", "-s", "-L", "--max-time", "6", url, timeout=8.0)
        if rc == 0 and out:
            parsed = _parse_geo_payload(out, kind)
            if parsed is not None:
                return parsed, f"adb_curl:{kind}"
    # Фоллбэк для Android без curl: HTTP-запрос через встроенный toybox nc
    http_req = (
        'printf "GET /json/?fields=status,country,countryCode,city,isp,query HTTP/1.1\\r\\n'
        'Host: ip-api.com\\r\\nConnection: close\\r\\n\\r\\n" | toybox nc -w 6 ip-api.com 80'
    )
    rc, out = _adb_shell(adb, transport, http_req, timeout=9.0)
    if rc == 0 and out:
        body = out.split("\r\n\r\n", 1)[-1] if "\r\n\r\n" in out else out.split("\n\n", 1)[-1]
        parsed = _parse_geo_payload(body.strip(), "ip-api")
        if parsed is not None:
            return parsed, "adb_nc:ip-api"
    return None


def _parse_bounds_center(bounds_str: str) -> tuple[int, int] | None:
    match = re.fullmatch(r"\[(\d+),(\d+)\]\[(\d+),(\d+)\]", bounds_str.strip())
    if not match:
        return None
    x1, y1, x2, y2 = map(int, match.groups())
    return (x1 + x2) // 2, (y1 + y2) // 2


def _dump_ui_xml(adb: AdbClient, transport: str) -> str:
    remote = "/sdcard/droidhub_net_ui.xml"
    _adb_shell(adb, transport, "uiautomator", "dump", remote, timeout=8.0)
    rc, xml = _adb_shell(adb, transport, "cat", remote, timeout=5.0)
    return xml if rc == 0 else ""


def _find_node_bounds(xml: str, resource_id: str) -> tuple[str, tuple[int, int] | None]:
    pattern = re.compile(
        r'<node\b[^>]*resource-id="' + re.escape(resource_id) + r'"[^>]*>',
        re.IGNORECASE,
    )
    match = pattern.search(xml)
    if not match:
        return "", None
    tag = match.group(0)
    text_m = re.search(r'text="([^"]*)"', tag)
    bounds_m = re.search(r'bounds="([^"]*)"', tag)
    text_val = text_m.group(1) if text_m else ""
    center = _parse_bounds_center(bounds_m.group(1)) if bounds_m else None
    return text_val, center


def ensure_v2box_connected(adb: AdbClient, transport: str) -> tuple[bool, str]:
    """Открывает V2Box и нажимает кнопку подключения, если VPN ещё не активен."""
    _adb_shell(
        adb,
        transport,
        "monkey",
        "-p",
        V2BOX_PACKAGE,
        "-c",
        "android.intent.category.LAUNCHER",
        "1",
        timeout=8.0,
    )
    sleep(1.5)
    xml = _dump_ui_xml(adb, transport)
    if not xml:
        return False, "Не удалось прочитать экран V2Box по ADB."

    status_text, _ = _find_node_bounds(xml, f"{V2BOX_PACKAGE}:id/tv_status2")
    low = status_text.lower()
    if "подключено" in low and "не подключено" not in low:
        return True, "V2Box уже подключён."
    if "connected" in low and "disconnected" not in low:
        return True, "V2Box уже подключён."

    _, btn_center = _find_node_bounds(xml, f"{V2BOX_PACKAGE}:id/buttonConnect2")
    if btn_center is None:
        return False, "Кнопка подключения V2Box не найдена на экране."

    _adb_shell(adb, transport, "input", "tap", str(btn_center[0]), str(btn_center[1]), timeout=5.0)
    sleep(1.5)

    # Обработка системного диалога разрешения VPN при первом запуске
    after_xml = _dump_ui_xml(adb, transport)
    if "com.android.vpndialogs" in after_xml or "android:id/button1" in after_xml:
        btn_text, ok_center = _find_node_bounds(after_xml, "android:id/button1")
        if ok_center is not None and btn_text.strip().upper() in {"OK", "ОК", "ALLOW", "РАЗРЕШИТЬ"}:
            _adb_shell(adb, transport, "input", "tap", str(ok_center[0]), str(ok_center[1]), timeout=5.0)
            sleep(1.5)
            after_xml = _dump_ui_xml(adb, transport)

    final_status, _ = _find_node_bounds(after_xml, f"{V2BOX_PACKAGE}:id/tv_status2")
    final_low = final_status.lower()
    if ("подключено" in final_low and "не подключено" not in final_low) or (
        "connected" in final_low and "disconnected" not in final_low
    ):
        return True, "V2Box запущен и подключён."
    return True, "Профиль отправлен, кнопка подключения V2Box нажата."


def _probe_geo_via_http_proxy(endpoint: str) -> tuple[tuple[str, str, str, str, str], str] | None:
    """Проверяет внешний IP и страну HTTP-прокси со стороны десктопа."""
    if not validate_proxy_endpoint(endpoint):
        return None
    opener = build_opener(ProxyHandler({"http": f"http://{endpoint}", "https": f"http://{endpoint}"}))
    for url, kind in _GEO_ENDPOINTS:
        try:
            req = Request(url, headers={"User-Agent": "DroidHub-NetworkCheck/1.0"})
            with opener.open(req, timeout=6.0) as resp:
                raw = resp.read(8192).decode("utf-8", errors="replace")
            parsed = _parse_geo_payload(raw, kind)
            if parsed is not None:
                return parsed, f"proxy_check:{kind}"
        except (OSError, URLError, ValueError):
            continue
    return None


class NetworkService:
    """Единая точка управления сетью парка телефонов и каскадами."""

    def __init__(
        self,
        store: NetworkStore | None = None,
        *,
        proxy_db_path: Path | None = None,
    ) -> None:
        self.store = store or NetworkStore()
        self._proxy_db_path = proxy_db_path or (get_default_storage_dir() / "network-profiles.sqlite3")

    def _profiles(self, adb: AdbClient):
        from desktop.network_profiles import NetworkProfiles

        return NetworkProfiles(adb, self._proxy_db_path)

    def resolve_vless_uri(self, binding: PhoneNetworkBinding, cascade: CascadeProfile | None) -> str:
        if binding.vless_uri.strip():
            return binding.vless_uri.strip()
        if cascade and cascade.vless_template.strip():
            tpl = cascade.vless_template.strip()
            return (
                tpl.replace("{slot}", binding.slot_name or binding.serial)
                .replace("{serial}", binding.serial)
                .replace("{entry_host}", cascade.entry_host)
                .replace("{entry_port}", str(cascade.entry_port))
                .replace("{exit_host}", cascade.exit_host)
                .replace("{exit_port}", str(cascade.exit_port))
            )
        return ""

    def probe_phone(self, adb: AdbClient, serial: str) -> PhoneExitState:
        """Собирает состояние Android-сети и проверяет фактический выходной IP/страну."""
        checked_at = datetime.now(timezone.utc).isoformat(timespec="seconds")
        binding = self.store.get_binding(serial)

        inspection = inspect_android_network(adb, serial)
        if inspection.snapshot is None:
            state = PhoneExitState(
                serial=serial,
                checked_at=checked_at,
                last_error=inspection.message or "Не удалось прочитать сетевое состояние Android.",
            )
            return self.store.save_exit_state(state)

        snap = inspection.snapshot
        vpn_active = snap.connectivity.vpn
        private_dns = snap.private_dns_mode or ""
        wifi_ssid = snap.wifi_ssid or ""

        try:
            transport = _target(adb.list_devices(), serial)
            raw_proxy = _setting(adb, transport, "http_proxy")
            http_proxy = "" if raw_proxy in ("", "null", ":0") else raw_proxy
        except (USBProxyError, AdbClientError, OSError):
            transport = ""
            http_proxy = ""

        geo = _probe_geo_on_device(adb, transport) if transport else None
        if geo is None and binding and binding.mode == "http_proxy" and binding.endpoint:
            geo = _probe_geo_via_http_proxy(binding.endpoint)
        elif geo is None and http_proxy and validate_proxy_endpoint(http_proxy):
            geo = _probe_geo_via_http_proxy(http_proxy)

        if geo is not None:
            (ip, cc, cname, city, isp), method = geo
            state = PhoneExitState(
                serial=serial,
                exit_ip=ip,
                country_code=cc,
                country_name=cname,
                city=city,
                isp=isp,
                vpn_active=vpn_active,
                http_proxy=http_proxy,
                private_dns_mode=private_dns,
                wifi_ssid=wifi_ssid,
                probe_method=method,
                checked_at=checked_at,
                last_error="",
            )
        else:
            err = "Не удалось определить внешний IP (на телефоне нет curl или нет выхода в интернет)."
            if binding and binding.mode == "vless_cascade" and vpn_active is False:
                err = "VPN (V2Box) на телефоне не активен."
            state = PhoneExitState(
                serial=serial,
                vpn_active=vpn_active,
                http_proxy=http_proxy,
                private_dns_mode=private_dns,
                wifi_ssid=wifi_ssid,
                probe_method="android_only",
                checked_at=checked_at,
                last_error=err,
            )
        return self.store.save_exit_state(state)

    def apply_binding(self, adb: AdbClient, serial: str) -> tuple[bool, str]:
        """Применяет сетевую привязку к телефону (HTTP-прокси, сброс или отправка VLESS в V2Box)."""
        binding = self.store.get_binding(serial)
        if binding is None:
            return False, "Для телефона не настроена сетевая привязка."
        cascade = self.store.get_cascade(binding.cascade_id) if binding.cascade_id else self.store.get_active_cascade()

        if binding.mode == "direct":
            res = self._profiles(adb).run([serial], "clear")
            return (res[0].ok, res[0].message) if res else (False, "Не удалось сбросить прокси.")

        if binding.mode == "http_proxy":
            endpoint = binding.endpoint or (
                f"{cascade.entry_host}:{cascade.entry_port}" if cascade and cascade.entry_host else ""
            )
            if not validate_proxy_endpoint(endpoint):
                return False, "Укажите корректный HTTP-прокси в формате host:port."
            res = self._profiles(adb).run([serial], "apply", endpoint)
            return (res[0].ok, res[0].message) if res else (False, "Не удалось применить HTTP-прокси.")

        if binding.mode == "vless_cascade":
            uri = self.resolve_vless_uri(binding, cascade)
            if not uri or not uri.startswith("vless://"):
                return False, "Не задана VLESS-ссылка или шаблон каскада для этого телефона."
            try:
                with claim_device_input(serial) as journal:
                    devices, instance = _capture_proxy_inventory(adb)
                    if instance is None:
                        return False, "Не удалось подтвердить экземпляр ADB."
                    transport = _target(devices, serial)
                    intent = journal.begin(serial, "send_vless")
                    try:
                        _check_proxy_server(instance)
                    except USBProxyError:
                        journal.finish(serial, intent, "not_sent")
                        raise
                    rc, output = _adb_shell(
                        adb,
                        transport,
                        "am",
                        "start",
                        "-W",
                        "-a",
                        "android.intent.action.SEND",
                        "-t",
                        "text/plain",
                        "--es",
                        "android.intent.extra.TEXT",
                        quote(uri),
                        V2BOX_PACKAGE,
                        timeout=8.0,
                    )
                    _check_proxy_server(instance)
                    if rc != 0 or "Status: ok" not in output.splitlines():
                        return False, "Исход передачи VLESS-профиля неизвестен. Проверьте V2Box на телефоне."
                    journal.finish(serial, intent, "confirmed")
            except (USBProxyError, DeviceInputBusyError, InputJournalError, AdbClientError, OSError) as exc:
                return False, str(exc) or "Телефон не найден по USB."
            sleep(0.8)
            _, conn_msg = ensure_v2box_connected(adb, transport)
            return True, f"VLESS-профиль отправлен в V2Box. {conn_msg}"

        return False, f"Режим {binding.mode} пока требует ручной настройки на телефоне."

    def rotate_ip(self, adb: AdbClient | None, serial: str) -> tuple[bool, str]:
        """Дёргает URL ротации мобильного/резидентного прокси и перепроверяет IP."""
        binding = self.store.get_binding(serial)
        if binding is None or not binding.rotation_url:
            return False, "Для телефона не задан URL ротации IP."
        try:
            req = Request(binding.rotation_url, headers={"User-Agent": "DroidHub-Rotate/1.0"})
            with urlopen(req, timeout=10.0) as resp:
                status = getattr(resp, "status", 200)
                if status >= 400:
                    return False, f"Сервер ротации вернул HTTP {status}."
        except (OSError, URLError, ValueError) as exc:
            return False, f"Ошибка запроса ротации: {exc}"
        if adb is not None:
            self.probe_phone(adb, serial)
        return True, "Запрос ротации IP выполнен."

    def diagnose_phone(self, adb: AdbClient, serial: str) -> DiagnosticReport:
        """Проводит пошаговую диагностику сети телефона и предлагает действия по починке."""
        steps: list[DiagnosticStep] = []
        binding = self.store.get_binding(serial)
        cascade = (
            self.store.get_cascade(binding.cascade_id)
            if binding and binding.cascade_id
            else self.store.get_active_cascade()
        )

        # 1. USB / ADB
        try:
            transport = _target(adb.list_devices(), serial)
            steps.append(DiagnosticStep("usb", "USB / ADB подключение", "ok", f"Активно (transport_id={transport})"))
        except (USBProxyError, AdbClientError, OSError) as exc:
            steps.append(DiagnosticStep("usb", "USB / ADB подключение", "error", str(exc) or "Телефон недоступен по USB"))
            return DiagnosticReport(serial, False, tuple(steps))

        # 2. Каскад / Серверы
        if cascade is not None and binding and binding.mode == "vless_cascade":
            health = check_cascade_health(cascade, timeout=2.5)
            if health.ok:
                parts = []
                if health.entry:
                    parts.append(f"Мост {health.entry.latency_ms} мс")
                if health.exit_node:
                    parts.append(f"Выход {health.exit_node.latency_ms} мс")
                steps.append(DiagnosticStep("cascade", f"Каскад «{cascade.name}»", "ok", ", ".join(parts)))
            else:
                bad = [n for n in (health.entry, health.exit_node) if n and not n.ok]
                msg = "; ".join(f"{n.label} ({n.host}:{n.port}): {n.error}" for n in bad)
                steps.append(DiagnosticStep("cascade", f"Каскад «{cascade.name}»", "error", msg))

        # 3. Пробивка состояния телефона
        state = self.probe_phone(adb, serial)

        # 4. Wi-Fi / Подключение
        if state.wifi_ssid:
            steps.append(DiagnosticStep("wifi", "Wi-Fi на телефоне", "ok", f"Подключён к {state.wifi_ssid}"))
        else:
            steps.append(DiagnosticStep("wifi", "Wi-Fi на телефоне", "warn", "SSID не определён (проверьте Wi-Fi)"))

        # 5. Private DNS
        if state.private_dns_mode == "hostname":
            steps.append(
                DiagnosticStep(
                    "dns",
                    "Private DNS",
                    "warn",
                    "Включён строгий Private DNS (hostname) — возможна утечка или конфликт с прокси.",
                    fix_id="disable_private_dns",
                    fix_label="Отключить Private DNS",
                )
            )
        else:
            steps.append(
                DiagnosticStep("dns", "Private DNS", "ok", f"Режим: {state.private_dns_mode or 'выключен'}")
            )

        # 6. Транспорт прокси/VPN
        mode = binding.mode if binding else "direct"
        if mode == "vless_cascade":
            if state.vpn_active:
                steps.append(DiagnosticStep("vpn", "VPN / V2Box", "ok", "VPN-туннель активен"))
            else:
                steps.append(
                    DiagnosticStep(
                        "vpn",
                        "VPN / V2Box",
                        "error",
                        "VPN-туннель не активен. Передайте профиль в V2Box и включите переключатель.",
                        fix_id="apply_binding",
                        fix_label="Отправить VLESS в V2Box",
                    )
                )
        elif mode == "http_proxy":
            expected_ep = binding.endpoint if binding else ""
            if expected_ep and state.http_proxy == expected_ep:
                steps.append(DiagnosticStep("proxy", "HTTP-прокси Android", "ok", f"Назначен {state.http_proxy}"))
            else:
                steps.append(
                    DiagnosticStep(
                        "proxy",
                        "HTTP-прокси Android",
                        "error",
                        f"Ожидался {expected_ep or '—'}, фактически: {state.http_proxy or 'не задан'}",
                        fix_id="apply_binding",
                        fix_label="Применить HTTP-прокси",
                    )
                )
        elif state.http_proxy:
            steps.append(
                DiagnosticStep(
                    "proxy",
                    "HTTP-прокси Android",
                    "warn",
                    f"Обнаружен системный прокси {state.http_proxy} при режиме {mode}",
                    fix_id="clear_proxy",
                    fix_label="Сбросить HTTP-прокси",
                )
            )

        # 7. Выходной IP и страна
        expected_cc = resolve_expected_country(binding, cascade)
        if state.exit_ip:
            if country_matches(state.country_code, expected_cc):
                steps.append(
                    DiagnosticStep(
                        "exit",
                        "Выходной IP и страна",
                        "ok",
                        f"{state.exit_ip} ({state.country_code or '?'}) [{state.probe_method}]",
                    )
                )
            else:
                steps.append(
                    DiagnosticStep(
                        "exit",
                        "Выходной IP и страна",
                        "error",
                        f"Страна {state.country_code or '?'} не совпадает с ожидаемой ({expected_cc})! IP: {state.exit_ip}",
                        fix_id="rotate_ip" if (binding and binding.rotation_url) else "apply_binding",
                        fix_label="Сменить IP (Ротация)" if (binding and binding.rotation_url) else "Переприменить привязку",
                    )
                )
        else:
            steps.append(
                DiagnosticStep(
                    "exit",
                    "Выходной IP и страна",
                    "error",
                    state.last_error or "Внешний IP не определён.",
                    fix_id="probe_ip",
                    fix_label="Повторить проверку IP",
                )
            )

        overall_ok = all(step.status != "error" for step in steps)
        return DiagnosticReport(serial, overall_ok, tuple(steps), exit_state=state)

    def apply_fix(self, adb: AdbClient, serial: str, fix_id: str) -> tuple[bool, str]:
        """Выполняет одно из рекомендуемых действий по устранению сетевой неполадки."""
        if fix_id == "apply_binding":
            return self.apply_binding(adb, serial)
        if fix_id == "clear_proxy":
            res = self._profiles(adb).run([serial], "clear")
            return (res[0].ok, res[0].message) if res else (False, "Не удалось сбросить прокси.")
        if fix_id == "rotate_ip":
            return self.rotate_ip(adb, serial)
        if fix_id == "probe_ip":
            state = self.probe_phone(adb, serial)
            return bool(state.exit_ip), (f"IP: {state.exit_ip} ({state.country_code})" if state.exit_ip else state.last_error)
        if fix_id == "disable_private_dns":
            try:
                transport = _target(adb.list_devices(), serial)
                _setting(adb, transport, "private_dns_mode", "off")
                return True, "Private DNS отключён (off)."
            except (USBProxyError, AdbClientError, OSError) as exc:
                return False, str(exc) or "Не удалось изменить Private DNS."
        return False, f"Неизвестное действие починки: {fix_id}"

    def check_scenario_network_preflight(
        self,
        serial: str,
        required_country: str,
        *,
        adb: AdbClient | None = None,
        max_age_seconds: int = 300,
    ) -> PreflightNetworkVerdict:
        """Проверяет перед запуском сценария, соответствует ли выходной IP требуемой стране."""
        req = required_country.strip().upper()
        if not req:
            return PreflightNetworkVerdict(True, "Проверка страны не требуется.", serial, "")

        state = self.store.get_exit_state(serial)
        stale = True
        if state is not None and state.checked_at and state.exit_ip:
            try:
                checked_dt = datetime.fromisoformat(state.checked_at)
                age = (datetime.now(timezone.utc) - checked_dt).total_seconds()
                stale = age > max_age_seconds
            except ValueError:
                stale = True

        if (state is None or stale or not state.exit_ip) and adb is not None:
            state = self.probe_phone(adb, serial)

        if state is None or not state.exit_ip:
            detail = state.last_error if state and state.last_error else "Внешний IP телефона не подтверждён в модуле «Сеть»."
            return PreflightNetworkVerdict(False, detail, serial, req)

        if not country_matches(state.country_code, req):
            return PreflightNetworkVerdict(
                False,
                f"Неверная страна IP: получено {state.country_code or '?'} ({state.exit_ip}), требуется {req}.",
                serial,
                req,
                exit_ip=state.exit_ip,
                country_code=state.country_code,
                probe_method=state.probe_method,
            )

        return PreflightNetworkVerdict(
            True,
            f"Страна IP подтверждена: {state.country_code} ({state.exit_ip}).",
            serial,
            req,
            exit_ip=state.exit_ip,
            country_code=state.country_code,
            probe_method=state.probe_method,
        )
