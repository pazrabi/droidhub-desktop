"""Универсальный сетевой сервис DroidHub: каскады, пробивка IP/страны, диагностика и pre-flight для сценариев."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass, replace
from datetime import datetime, timezone
from hashlib import sha256
import json
from pathlib import Path
from ipaddress import ip_address
from shlex import quote
import socket
import subprocess
from time import monotonic, sleep
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

from desktop.adb_client import AdbClient, AdbClientError
from desktop.android_ui import AndroidUIError, Shell, UITree, dismiss_popup, wait_for_screen
from desktop.android_network import inspect_android_network
from desktop.device_input import DeviceInputBusyError, claim_device_input
from desktop.input_journal import InputJournalError
from desktop.link_storage import get_default_storage_dir
from desktop.network_profiles import NetworkProfiles, read_global_proxy
from desktop.network_store import (
    CascadeProfile,
    NetworkStore,
    PhoneExitState,
    PhoneNetworkBinding,
    PhoneRouteObservation,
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


def _probe_geo_on_device(adb: AdbClient, transport: str, *, proxy: str = "") -> tuple[tuple[str, str, str, str, str], str] | None:
    """Пробует получить внешний IP и страну с телефона (через curl или toybox nc)."""
    proxy_args = ["--proxy", f"http://{proxy}", "--noproxy", "''"] if proxy else ["--proxy", "''"]
    for url, kind in _GEO_ENDPOINTS:
        rc, out = _adb_shell(adb, transport, "curl", "-fsL", "--max-time", "6", *proxy_args, quote(url), timeout=8.0)
        if rc == 0 and out:
            parsed = _parse_geo_payload(out, kind)
            if parsed is not None and _valid_probe_ip(parsed[0]):
                return parsed, f"adb_curl:{kind}"
    if proxy:
        return None
    # Фоллбэк для Android без curl: HTTP-запрос через встроенный toybox nc.
    # sleep 2 удерживает stdin открытым до прихода ответа через каскад;
    # 208.95.112.1 идёт первым на случай, если adb shell не резолвит DNS.
    for target_host in ("208.95.112.1", "ip-api.com"):
        http_req = (
            '(printf "GET /json/?fields=status,country,countryCode,city,isp,query HTTP/1.1\\r\\n'
            f'Host: ip-api.com\\r\\nConnection: close\\r\\n\\r\\n"; sleep 2) | toybox nc -w 6 {target_host} 80'
        )
        rc, out = _adb_shell(adb, transport, http_req, timeout=10.0)
        if rc == 0 and out:
            body = out.split("\r\n\r\n", 1)[-1] if "\r\n\r\n" in out else out.split("\n\n", 1)[-1]
            parsed = _parse_geo_payload(body.strip(), "ip-api")
            if parsed is not None and _valid_probe_ip(parsed[0]):
                return parsed, "adb_nc:ip-api"
    return None


def _v2box_connected(tree: UITree) -> bool:
    node = tree.find(resource_id=f"{V2BOX_PACKAGE}:id/tv_status2", package=V2BOX_PACKAGE)
    status = node.text.strip().casefold() if node else ""
    return ("подключено" in status and "не подключено" not in status) or (
        "connected" in status and "disconnected" not in status and "not connected" not in status
    )


def ensure_v2box_connected(shell: Shell, tap: Callable[[int, int], None]) -> tuple[bool, str]:
    """Подтвердить подключение в V2Box, соблюдая границы системного VPN-диалога."""
    button_id = f"{V2BOX_PACKAGE}:id/buttonConnect2"
    try:
        shell(["monkey", "-p", V2BOX_PACKAGE, "-c", "android.intent.category.LAUNCHER", "1"], 8.0)
        tree = wait_for_screen(shell, lambda tree: _v2box_connected(tree) or tree.find(
            resource_id=button_id, package=V2BOX_PACKAGE,
        ) is not None)
        if _v2box_connected(tree):
            return True, "V2Box уже подключён."
        button = tree.find(resource_id=button_id, package=V2BOX_PACKAGE)
        if button.center is None:
            return False, "Кнопка подключения V2Box недоступна."
        tap(*button.center)
        dialog = "com.android.vpndialogs"
        after = wait_for_screen(shell, lambda tree: _v2box_connected(tree) or tree.find(package=dialog) is not None)
        if not _v2box_connected(after):
            if not dismiss_popup(after, package=dialog, resource_id="android:id/button1",
                                 labels=frozenset({"ok", "ок", "allow", "разрешить"}), tap=tap):
                return False, "Подтвердите запрос VPN на телефоне."
            wait_for_screen(shell, _v2box_connected)
        return True, "V2Box запущен и подключён."
    except AndroidUIError:
        return False, "Подключение в V2Box не подтверждено. Проверьте экран телефона."


def _valid_probe_ip(value: str) -> bool:
    try:
        ip_address(value)
    except ValueError:
        return False
    return True


def http_proxy_endpoint(binding: PhoneNetworkBinding, cascade: CascadeProfile | None) -> str:
    return binding.endpoint or (
        f"{cascade.entry_host}:{cascade.entry_port}" if cascade and cascade.entry_host else ""
    )


def fresh_exit_state(state: PhoneExitState, max_age_seconds: int = 300) -> bool:
    try:
        age = (datetime.now(timezone.utc) - datetime.fromisoformat(state.checked_at)).total_seconds()
    except (ValueError, TypeError):
        return False
    return 0 <= age <= max_age_seconds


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

    def profile_key(self, binding: PhoneNetworkBinding | None, cascade: CascadeProfile | None) -> str:
        if binding is None:
            return ""
        target = ""
        if binding.mode == "http_proxy":
            target = http_proxy_endpoint(binding, cascade)
        elif binding.mode == "vless_cascade":
            target = self.resolve_vless_uri(binding, cascade)
        elif binding.mode == "socks5_proxy":
            target = binding.endpoint
        profile = (binding.mode, target, binding.cascade_id or (cascade.id if cascade else ""),
                   resolve_expected_country(binding, cascade))
        return sha256(json.dumps(profile).encode()).hexdigest()

    def _binding_and_cascade(self, serial: str) -> tuple[PhoneNetworkBinding | None, CascadeProfile | None]:
        binding = self.store.get_binding(serial)
        if binding is None or binding.mode == "direct":
            return binding, None
        cascade = self.store.get_cascade(binding.cascade_id) if binding.cascade_id else self.store.get_active_cascade()
        return binding, cascade

    def _observe_application(self, adb: AdbClient, transport: str, binding: PhoneNetworkBinding | None,
                             cascade: CascadeProfile | None, proxy: str | None, vpn: bool | None) -> str:
        if binding is None:
            return "unassigned"
        if binding.mode == "http_proxy":
            endpoint = http_proxy_endpoint(binding, cascade)
            if not validate_proxy_endpoint(endpoint):
                return "incomplete"
            return "matched" if proxy == endpoint else "mismatch"
        if binding.mode == "direct":
            if proxy != ":0" or vpn is True:
                return "mismatch"
            return "matched" if vpn is False else "unknown"
        if binding.mode != "vless_cascade":
            return "unsupported"
        if not self.resolve_vless_uri(binding, cascade).startswith("vless://"):
            return "incomplete"
        if vpn is not True:
            return "mismatch" if vpn is False else "unknown"
        rc, output = _adb_shell(adb, transport, "dumpsys", "vpn_management")
        owners = {line.partition(":")[2].strip() for line in output.splitlines()
                  if line.partition(":")[0].strip().isdecimal()}
        if rc == 0 and owners == {V2BOX_PACKAGE}:
            return "v2box"
        if rc == 0 and owners and V2BOX_PACKAGE not in owners:
            return "other_vpn"
        return "vpn_unknown"

    def probe_phone(self, adb: AdbClient, serial: str) -> PhoneExitState:
        """Сверяет настройки и проверяет интернет на том же USB-подключении."""
        binding, cascade = self._binding_and_cascade(serial)
        try:
            devices, instance = _capture_proxy_inventory(adb)
            transport = _target(devices, serial)
            inspection = inspect_android_network(adb, serial)
            snap = inspection.snapshot
            if snap is None:
                raise USBProxyError(inspection.message or "Не удалось прочитать сетевое состояние Android.")
            vpn = snap.connectivity.vpn

            def read_proxy() -> tuple[str | None, str | None]:
                return read_global_proxy(lambda key: _setting(adb, transport, key))

            proxy, proxy_error = read_proxy()
            application = self._observe_application(adb, transport, binding, cascade, proxy, vpn)
            # Android curl/Nc не обязаны учитывать системный HTTP-прокси. Передаём считанный
            # адрес явно, а для PAC и сторонних конфигураций оставляем только системный статус.
            endpoint = proxy if proxy and validate_proxy_endpoint(proxy) else ""
            geo = _probe_geo_on_device(adb, transport, proxy=endpoint) if proxy_error is None else None
            if proxy_error is None and (proxy, proxy_error) != read_proxy():
                raise USBProxyError("Прокси изменился во время проверки. Повторите проверку сети.")
            _check_proxy_server(instance)
            if _target(adb.list_devices(), serial) != transport:
                raise USBProxyError("USB-подключение изменилось. Повторите проверку сети.")
        except (USBProxyError, AdbClientError, OSError) as exc:
            return self.store.save_exit_state(PhoneExitState(serial=serial, last_error=str(exc)))

        ip, cc, country, city, isp = geo[0] if geo else ("", "", "", "", "")
        error = ""
        if geo is None:
            if proxy_error:
                error = proxy_error
            elif endpoint and _adb_shell(adb, transport, "command -v curl")[0] != 0:
                error = "На Android нет curl для проверки через HTTP-прокси."
            else:
                error = "Android не получил ответ от сервисов проверки внешнего IP."
        return self.store.save_exit_state(PhoneExitState(
            serial=serial, exit_ip=ip, country_code=cc, country_name=country, city=city, isp=isp,
            vpn_active=vpn, http_proxy=endpoint, private_dns_mode=snap.private_dns_mode or "",
            wifi_ssid=snap.wifi_ssid or "", probe_method=geo[1] if geo else "android_only",
            checked_at=datetime.now(timezone.utc).isoformat(), last_error=error,
            route=PhoneRouteObservation(
                self.profile_key(binding, cascade), transport, instance or "", application,
                snap.connectivity.internet_status or "",
            ),
        ))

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
            endpoint = http_proxy_endpoint(binding, cascade)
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

                    def shell(args: list[str], timeout: float) -> str:
                        _check_proxy_server(instance)
                        rc, output = _adb_shell(adb, transport, *args, timeout=timeout)
                        _check_proxy_server(instance)
                        if rc != 0:
                            raise AndroidUIError("Команда V2Box не завершилась.")
                        return output

                    def tap(x: int, y: int) -> None:
                        if _target(adb.list_devices(), serial) != transport:
                            raise USBProxyError("USB-подключение изменилось при настройке V2Box.")
                        _check_proxy_server(instance)
                        tap_intent = journal.begin(serial, "v2box_tap")
                        shell(["input", "tap", str(x), str(y)], 5.0)
                        journal.finish(serial, tap_intent, "confirmed")

                    connected, message = ensure_v2box_connected(shell, tap)
                    return connected, f"VLESS-профиль отправлен в V2Box. {message}"
            except (USBProxyError, DeviceInputBusyError, InputJournalError, AdbClientError, OSError) as exc:
                return False, str(exc) or "Телефон не найден по USB."

        return False, f"Режим {binding.mode} пока требует ручной настройки на телефоне."

    def rotate_ip(self, adb: AdbClient | None, serial: str) -> tuple[bool, str]:
        """Дёргает URL ротации мобильного/резидентного прокси и перепроверяет IP."""
        binding = self.store.get_binding(serial)
        if binding is None or not binding.rotation_url:
            return False, "Для телефона не задан URL ротации IP."
        if adb is None:
            return False, "Подключите телефон по USB, чтобы подтвердить выходной IP."

        def observe(transport: str, instance: str):
            _check_proxy_server(instance)
            if _target(adb.list_devices(), serial) != transport:
                raise USBProxyError("USB-подключение изменилось во время ротации.")
            proxy = _setting(adb, transport, "http_proxy") if binding.mode == "http_proxy" else ""
            if binding.mode == "http_proxy":
                cascade = self.store.get_cascade(binding.cascade_id) if binding.cascade_id else self.store.get_active_cascade()
                expected = http_proxy_endpoint(binding, cascade)
                if proxy != expected or not validate_proxy_endpoint(proxy):
                    return None
            if binding.mode == "vless_cascade":
                inspection = inspect_android_network(adb, serial)
                if inspection.snapshot is None or inspection.snapshot.connectivity.vpn is not True:
                    return None
                _check_proxy_server(instance)
            geo = _probe_geo_on_device(adb, transport, proxy=proxy)
            _check_proxy_server(instance)
            if _target(adb.list_devices(), serial) != transport:
                raise USBProxyError("USB-подключение изменилось во время ротации.")
            if geo is None:
                return None
            try:
                ip_address(geo[0][0])
            except ValueError:
                return None
            return geo

        try:
            endpoint = urlsplit(binding.rotation_url)
            if endpoint.scheme not in {"http", "https"} or not endpoint.hostname:
                return False, "Укажите URL ротации в формате HTTP или HTTPS."
            if binding.mode not in {"direct", "vless_cascade", "http_proxy"}:
                return False, "Для этого режима сеть телефона не может подтвердить ротацию."
            with claim_device_input(serial):
                devices, instance = _capture_proxy_inventory(adb)
                if instance is None:
                    return False, "Не удалось подтвердить экземпляр ADB."
                transport = _target(devices, serial)
                before = observe(transport, instance)
                if before is None:
                    return False, "До ротации внешний IP с телефона не подтверждён."
                request = Request(binding.rotation_url, headers={"User-Agent": "DroidHub-Rotate/1.0"})
                with urlopen(request, timeout=10.0) as response:
                    if not 200 <= response.status < 300:
                        return False, f"Сервер ротации вернул HTTP {response.status}."
                for attempt in range(3):
                    if attempt:
                        sleep(1.0)
                    after = observe(transport, instance)
                    if after and ip_address(after[0][0]) != ip_address(before[0][0]):
                        (ip, cc, country, city, isp), method = after
                        previous = self.store.get_exit_state(serial) or PhoneExitState(serial=serial)
                        self.store.save_exit_state(replace(
                            previous, exit_ip=ip, country_code=cc, country_name=country, city=city, isp=isp,
                            probe_method=method, checked_at=datetime.now(timezone.utc).isoformat(timespec="seconds"),
                            last_error="", route=None,
                        ))
                        return True, f"Телефон подтвердил смену выходного IP: {ip}."
        except (USBProxyError, DeviceInputBusyError, InputJournalError, AdbClientError) as exc:
            return False, str(exc)
        except (OSError, ValueError):
            return False, "Не удалось завершить запрос или подтвердить ротацию IP."
        return False, "Сервер принял запрос, но смена выходного IP телефона не подтверждена."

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
                tunnel = "V2Box активен" if state.route and state.route.application == "v2box" else "Android видит активный VPN"
                steps.append(DiagnosticStep("vpn", "VPN / V2Box", "warn", f"{tunnel}. Профиль внутри приложения не подтверждён."))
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
            expected_ep = http_proxy_endpoint(binding, cascade) if binding else ""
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

        binding, cascade = self._binding_and_cascade(serial)
        state = self.store.get_exit_state(serial)
        current = bool(
            state and state.exit_ip and state.probe_method.startswith(("adb_curl:", "adb_nc:"))
            and fresh_exit_state(state, max_age_seconds)
            and (state.route.profile_key == self.profile_key(binding, cascade) if state.route else binding is None)
        )
        if current and adb is not None and state is not None and state.route is not None:
            try:
                devices, instance = _capture_proxy_inventory(adb)
                current = bool(instance
                               and state.route.adb_instance == instance
                               and state.route.transport_id == _target(devices, serial))
            except (USBProxyError, AdbClientError, OSError):
                current = False
        if not current and adb is not None:
            state = self.probe_phone(adb, serial)
            current = bool(state.route and state.route.profile_key == self.profile_key(binding, cascade)
                           and state.exit_ip and fresh_exit_state(state, max_age_seconds))
        if not current or state is None:
            detail = state.last_error if state and state.last_error else "Внешний IP телефона не подтверждён. Проверьте сеть заново."
            return PreflightNetworkVerdict(False, detail, serial, req)
        if state.route and state.route.application in {"mismatch", "other_vpn", "incomplete", "unsupported"}:
            return PreflightNetworkVerdict(False, "Настройки Android не совпадают с выбранным профилем сети.", serial, req)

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
