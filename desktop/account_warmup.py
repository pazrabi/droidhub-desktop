"""Сценарий прогрева аккаунтов (браузер, соцсети) с поддержкой одиночного ввода и пула."""

from __future__ import annotations

from dataclasses import dataclass
import json
from pathlib import Path
import random
import re
from threading import Lock
import time
from typing import TYPE_CHECKING, Callable
import xml.etree.ElementTree as ET

from desktop.adb_client import AdbClient
from desktop.readiness_scenario import PROBE_FAILED, ProbeError, STEP_TRANSPORT, USB_SESSION_CHANGED
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.vault_store import ACCOUNT_FOLDERS, VaultError, VaultStore

if TYPE_CHECKING:
    from desktop.network_service import NetworkService

STEP_NETWORK_PREFLIGHT = "network_preflight"
STEP_ACCOUNT_LOOKUP = "account_lookup"
STEP_APP_LAUNCH = "app_launch"
STEP_AUTH = "auth"
STEP_WARMUP = "warmup"

ACCOUNT_NOT_ASSIGNED = "ACCOUNT_NOT_ASSIGNED"
SINGLE_MODE_MULTIPLE_TARGETS = "SINGLE_MODE_MULTIPLE_TARGETS"
AUTH_FAILED = "AUTH_FAILED"
APP_NOT_FOUND = "APP_NOT_FOUND"
POOL_FILE_NOT_FOUND = "POOL_FILE_NOT_FOUND"
POOL_EMPTY = "POOL_EMPTY"
NETWORK_COUNTRY_MISMATCH = "NETWORK_COUNTRY_MISMATCH"

# Платформы и соответствующие пакеты Android
PLATFORM_PACKAGES: dict[str, str] = {
    "browser": "com.android.chrome",
    "youtube": "com.google.android.youtube",
    "telegram": "org.telegram.messenger",
    "vk": "com.vkontakte.android",
    "tiktok": "com.zhiliaoapp.musically",
    "instagram": "com.instagram.android",
}

# Страницы авторизации
PLATFORM_AUTH_URLS: dict[str, str] = {
    "browser": "https://accounts.google.com/AddSession",
    "youtube": "https://m.youtube.com/signin",
    "telegram": "https://web.telegram.org",
    "vk": "https://m.vk.com/login",
    "tiktok": "https://www.tiktok.com/login",
    "instagram": "https://www.instagram.com/accounts/login/",
}

# Домашние страницы / ленты для прогрева
PLATFORM_FEED_URLS: dict[str, str] = {
    "browser": "https://www.google.com",
    "youtube": "https://www.youtube.com",
    "telegram": "https://web.telegram.org",
    "vk": "https://m.vk.com/feed",
    "tiktok": "https://www.tiktok.com",
    "instagram": "https://www.instagram.com/",
}

SEARCH_TOPICS: list[str] = [
    "новости технологий",
    "погода на неделю",
    "интересные рецепты",
    "новинки кино 2026",
    "путешествия по миру",
    "спорт и тренировки",
    "музыкальные новинки",
]

_POOL_LOCK = Lock()
_ACTIVE_SINGLE_TARGETS: set[str] = set()
_ACTIVE_SINGLE_LOCK = Lock()


@dataclass(frozen=True)
class AccountCredentials:
    login: str
    password: str
    extra: str = ""


def _parse_account_line(line: str) -> tuple[str | None, str, str, str]:
    """Разбирает строку аккаунта формата [device_id:]login:password[:extra]."""
    text = line.strip()
    if not text or text.startswith("#"):
        return None, "", "", ""

    # Поддерживаем разделители ':', ';', ','
    delimiter = ":" if ":" in text else (";" if ";" in text else ",")
    parts = [part.strip() for part in text.split(delimiter)]
    parts = [p for p in parts if p]

    if len(parts) >= 3:
        return parts[0], parts[1], parts[2], ":".join(parts[3:])
    elif len(parts) == 2:
        return None, parts[0], parts[1], ""
    elif len(parts) == 1:
        return None, parts[0], "", ""
    return None, "", "", ""


def resolve_account(
    device_id: str,
    *,
    mode: str = "pool",
    accounts_pool: str = "accounts.txt",
    login: str = "",
    password: str = "",
) -> AccountCredentials:
    """Определяет учетные данные для указанного устройства в режиме single или pool."""
    clean_mode = (mode or "pool").strip().lower()

    if clean_mode == "single":
        with _ACTIVE_SINGLE_LOCK:
            if login:
                if _ACTIVE_SINGLE_TARGETS and device_id not in _ACTIVE_SINGLE_TARGETS:
                    raise ProbeError(SINGLE_MODE_MULTIPLE_TARGETS)
                _ACTIVE_SINGLE_TARGETS.add(device_id)
        return AccountCredentials(login=login.strip(), password=password.strip())

    pool_path = Path(accounts_pool).expanduser()
    if not pool_path.is_file():
        alt_path = Path.cwd() / accounts_pool
        if alt_path.is_file():
            pool_path = alt_path
        else:
            raise ProbeError(POOL_FILE_NOT_FOUND)

    assignments_path = pool_path.with_suffix(".assigned.json")

    with _POOL_LOCK:
        assigned_map: dict[str, dict[str, str]] = {}
        if assignments_path.is_file():
            try:
                assigned_map = json.loads(assignments_path.read_text(encoding="utf-8"))
            except (json.JSONDecodeError, OSError):
                assigned_map = {}

        if device_id in assigned_map:
            cached = assigned_map[device_id]
            return AccountCredentials(
                login=cached.get("login", ""),
                password=cached.get("password", ""),
                extra=cached.get("extra", ""),
            )

        lines = pool_path.read_text(encoding="utf-8", errors="replace").splitlines()
        pool_accounts: list[tuple[str | None, AccountCredentials]] = []
        for line in lines:
            target_match, acc_login, acc_pass, acc_extra = _parse_account_line(line)
            if acc_login:
                pool_accounts.append((target_match, AccountCredentials(acc_login, acc_pass, acc_extra)))

        if not pool_accounts:
            raise ProbeError(POOL_EMPTY)

        for target_match, creds in pool_accounts:
            if target_match and (target_match == device_id or target_match in device_id):
                assigned_map[device_id] = {"login": creds.login, "password": creds.password, "extra": creds.extra}
                try:
                    assignments_path.write_text(json.dumps(assigned_map, indent=2, ensure_ascii=False), encoding="utf-8")
                except OSError:
                    pass
                return creds

        already_taken_logins = {entry.get("login") for entry in assigned_map.values()}
        for target_match, creds in pool_accounts:
            if not target_match and creds.login not in already_taken_logins:
                assigned_map[device_id] = {"login": creds.login, "password": creds.password, "extra": creds.extra}
                try:
                    assignments_path.write_text(json.dumps(assigned_map, indent=2, ensure_ascii=False), encoding="utf-8")
                except OSError:
                    pass
                return creds

        raise ProbeError(ACCOUNT_NOT_ASSIGNED)


def _safe_sleep(seconds: float, cancelled: Callable[[], bool]) -> bool:
    """Выполняет задержку с шагом 0.2с, немедленно прерываясь при cancelled()."""
    end_time = time.monotonic() + seconds
    while time.monotonic() < end_time:
        if cancelled():
            return False
        time.sleep(min(0.2, end_time - time.monotonic()))
    return True


def _get_screen_dimensions(probe: USBReadinessProbe, device_id: str, transport: str) -> tuple[int, int]:
    try:
        out = probe.shell(device_id, ["wm", "size"], timeout=4.0, expected_transport_id=transport)
        if isinstance(out, str):
            match = re.search(r"(\d+)x(\d+)", out)
            if match:
                return int(match.group(1)), int(match.group(2))
    except Exception:
        pass
    return 720, 1600


_BOUNDS_RE = re.compile(r"\[(\d+),(\d+)\]\[(\d+),(\d+)\]")
_ATTR_RE = re.compile(r'([a-zA-Z0-9_-]+)=("([^"]*)"|\'([^\']*)\')')


def _iter_ui_nodes(xml_text: str) -> list[dict[str, str]]:
    """Разбирает узлы UI-дампа через ElementTree с запасным построчным разбором."""
    if not isinstance(xml_text, str) or not xml_text.strip():
        return []
    try:
        root = ET.fromstring(xml_text)
        nodes = [elem.attrib for elem in root.iter() if elem.tag == "node"]
        if nodes:
            return nodes
    except ET.ParseError:
        pass
    nodes: list[dict[str, str]] = []
    for tag_match in re.finditer(r"<node\b([^>]*)>", xml_text, re.DOTALL):
        attrs: dict[str, str] = {}
        for attr_match in _ATTR_RE.finditer(tag_match.group(1)):
            val = attr_match.group(3) if attr_match.group(3) is not None else (attr_match.group(4) or "")
            attrs[attr_match.group(1)] = val
        if attrs:
            nodes.append(attrs)
    return nodes


def _parse_bounds(bounds: str) -> tuple[int, int, int, int] | None:
    match = _BOUNDS_RE.fullmatch((bounds or "").strip())
    if not match:
        return None
    x1, y1, x2, y2 = map(int, match.groups())
    if x2 <= x1 or y2 <= y1:
        return None
    return x1, y1, x2, y2


def _find_action_button(xml_text: str, keywords: tuple[str, ...]) -> tuple[int, int] | None:
    """Ищет координаты кнопки или активного элемента по тексту или content-desc."""
    nodes = _iter_ui_nodes(xml_text)
    if not nodes:
        return None
    lower_kws = tuple(k.strip().lower() for k in keywords if k and k.strip())
    partial_match: tuple[int, int] | None = None
    for attrs in nodes:
        if attrs.get("enabled") == "false":
            continue
        parsed = _parse_bounds(attrs.get("bounds", ""))
        if parsed is None:
            continue
        x1, y1, x2, y2 = parsed
        text = (attrs.get("text") or "").strip().lower()
        desc = (attrs.get("content-desc") or "").strip().lower()
        center = ((x1 + x2) // 2, (y1 + y2) // 2)
        for kw in lower_kws:
            if kw == text or kw == desc:
                return center
            if kw in text.split() or kw in desc.split():
                return center
            if partial_match is None and len(kw) >= 4 and (kw in text or kw in desc):
                partial_match = center
    return partial_match


def _extract_content_edit_texts(xml_text: str, *, screen_h: int = 1600) -> list[tuple[int, int]]:
    """Извлекает координаты полей ввода, исключая системную панель и адресную строку браузера."""
    coords: list[tuple[int, int]] = []
    nav_limit = max(1400, int(screen_h * 0.88))
    for attrs in _iter_ui_nodes(xml_text):
        if attrs.get("enabled") == "false":
            continue
        cls = (attrs.get("class") or "").lower()
        if "edittext" not in cls:
            continue
        parsed = _parse_bounds(attrs.get("bounds", ""))
        if parsed is None:
            continue
        x1, y1, x2, y2 = parsed
        res_id = (attrs.get("resource-id") or "").lower()
        # Исключаем верхнюю панель браузера / адресную строку
        if y2 <= 220:
            continue
        if any(ignored in res_id for ignored in ("url_bar", "location_bar", "search_box", "toolbar", "omnibox")):
            continue
        # Исключаем нижнюю панель навигации
        if y1 >= nav_limit:
            continue
        coords.append(((x1 + x2) // 2, (y1 + y2) // 2))
    return coords


def _perform_auth(
    probe: USBReadinessProbe,
    device_id: str,
    transport: str,
    target_platform: str,
    account: AccountCredentials,
    cancelled: Callable[[], bool],
) -> bool:
    """Выполняет вход в аккаунт с поддержкой двухэтапного ввода (логин -> далее -> пароль)."""
    if not account.login:
        # Аккаунт уже авторизован, пропускаем ввод
        return True

    screen_w, screen_h = _get_screen_dimensions(probe, device_id, transport)

    try:
        probe.shell(device_id, ["uiautomator", "dump", "/data/local/tmp/window_dump.xml"], timeout=6.0, expected_transport_id=transport)
        raw_xml = probe.shell(device_id, ["cat", "/data/local/tmp/window_dump.xml"], timeout=4.0, expected_transport_id=transport)
        xml_text = raw_xml if isinstance(raw_xml, str) else ""
    except Exception:
        xml_text = ""

    # Если уже авторизован на странице аккаунта Google или в приложении
    if "myaccount.google.com" in xml_text or "Вы вошли" in xml_text:
        return True

    content_fields = _extract_content_edit_texts(xml_text)
    is_google_flow = (
        "com.google.android.gms" in xml_text
        or "accounts.google.com" in xml_text
        or "android.webkit.WebView" in xml_text
    )

    # --- ЭТАП 1: Ввод логина ---
    if content_fields:
        lx, ly = content_fields[0]
        probe.input_tap(device_id, lx, ly, timeout=4.0, expected_transport_id=transport)
    elif is_google_flow:
        probe.input_tap(device_id, screen_w // 2, int(screen_h * 0.32), timeout=4.0, expected_transport_id=transport)
    else:
        probe.input_key(device_id, 61, timeout=4.0, expected_transport_id=transport)

    if not _safe_sleep(0.5, cancelled):
        return False
    probe.input_text(device_id, account.login, timeout=4.0, expected_transport_id=transport)
    if not _safe_sleep(0.5, cancelled):
        return False

    next_btn = _find_action_button(xml_text, ("Далее", "Next", "Продолжить", "Continue", "Вход", "Войти"))
    if next_btn:
        probe.input_tap(device_id, next_btn[0], next_btn[1], timeout=4.0, expected_transport_id=transport)
    elif is_google_flow:
        probe.input_tap(device_id, int(screen_w * 0.82), int(screen_h * 0.98), timeout=4.0, expected_transport_id=transport)
    else:
        probe.input_key(device_id, 66, timeout=4.0, expected_transport_id=transport)

    if not account.password:
        return True

    # Ожидание загрузки экрана пароля
    if not _safe_sleep(3.0, cancelled):
        return False

    # --- ЭТАП 2: Ввод пароля ---
    try:
        probe.shell(device_id, ["uiautomator", "dump", "/data/local/tmp/window_dump.xml"], timeout=6.0, expected_transport_id=transport)
        raw_pass = probe.shell(device_id, ["cat", "/data/local/tmp/window_dump.xml"], timeout=4.0, expected_transport_id=transport)
        xml_pass = raw_pass if isinstance(raw_pass, str) else ""
    except Exception:
        xml_pass = ""

    pass_fields = _extract_content_edit_texts(xml_pass)
    if pass_fields:
        px, py = pass_fields[0]
        probe.input_tap(device_id, px, py, timeout=4.0, expected_transport_id=transport)
    elif is_google_flow or "com.google.android.gms" in xml_pass:
        probe.input_tap(device_id, screen_w // 2, int(screen_h * 0.35), timeout=4.0, expected_transport_id=transport)
    else:
        probe.input_key(device_id, 61, timeout=4.0, expected_transport_id=transport)

    if not _safe_sleep(0.5, cancelled):
        return False
    probe.input_text(device_id, account.password, timeout=4.0, expected_transport_id=transport)
    if not _safe_sleep(0.5, cancelled):
        return False

    pass_next_btn = _find_action_button(xml_pass, ("Далее", "Next", "Войти", "Sign in", "Log in", "Продолжить"))
    if pass_next_btn:
        probe.input_tap(device_id, pass_next_btn[0], pass_next_btn[1], timeout=4.0, expected_transport_id=transport)
    elif is_google_flow or "com.google.android.gms" in xml_pass:
        probe.input_tap(device_id, int(screen_w * 0.82), int(screen_h * 0.98), timeout=4.0, expected_transport_id=transport)
    else:
        probe.input_key(device_id, 66, timeout=4.0, expected_transport_id=transport)

    _safe_sleep(3.5, cancelled)
    return True


def run_vault_account_warmup(
    probe: USBReadinessProbe, device_id: str, *, account_entry_id: str,
    cancelled: Callable[[], bool], **parameters,
) -> dict:
    if cancelled():
        return {"status": "cancelled", "safe_retry": True}
    try:
        entry = VaultStore().get(account_entry_id)
    except VaultError:
        entry = None
    if entry is None or entry.folder not in ACCOUNT_FOLDERS or not entry.login:
        return {"status": "failed", "step": STEP_ACCOUNT_LOOKUP, "code": ACCOUNT_NOT_ASSIGNED, "safe_retry": True}
    result = run_account_warmup(
        probe, device_id, account_credentials=AccountCredentials(entry.login, entry.password),
        cancelled=cancelled, **parameters,
    )
    for field in ("account", "network", "network_error"):
        result.pop(field, None)
    return result


def run_account_warmup(
    probe: USBReadinessProbe,
    device_id: str,
    *,
    mode: str = "pool",
    accounts_pool: str = "accounts.txt",
    login: str = "",
    password: str = "",
    platform: str = "browser",
    duration_cycles: int = 5,
    required_country: str = "",
    network_service: NetworkService | None = None,
    account_credentials: AccountCredentials | None = None,
    cancelled: Callable[[], bool],
    on_step: Callable[[dict], None] | None = None,
) -> dict:
    """Выполняет полный цикл прогрева аккаунта на выбранном USB-устройстве."""
    steps = []
    result = {"device_id": device_id, "route": "usb", "steps": steps, "safe_retry": True}

    def evaluate(step: str, action: Callable[[], object]) -> object:
        if cancelled():
            result.update(step=step, status="cancelled")
            return None
        try:
            value = action()
            code = None
        except ProbeError as exc:
            value, code = None, exc.code
        except Exception:
            value, code = None, PROBE_FAILED

        if cancelled():
            result.update(step=step, status="cancelled")
            return None

        status = "failed" if (code or value is False) else "succeeded"
        entry = {"id": step, "status": status}
        if code:
            entry["code"] = code
        steps.append(entry)
        if on_step is not None:
            on_step(entry)
        result.update(step=step, status=status, code=code, safe_retry=code not in {USB_SESSION_CHANGED, "INPUT_OUTCOME_UNKNOWN"})
        if status == "succeeded":
            result["last_ok_step"] = step
        return value

    def check_transport() -> str:
        transport = probe.check_transport(device_id, timeout=3.0).transport_id
        if not transport:
            raise ProbeError(PROBE_FAILED)
        return transport

    if cancelled():
        return {**result, "status": "cancelled"}

    # 1. Шаг проверки транспорта
    transport = evaluate(STEP_TRANSPORT, check_transport)
    if transport is None:
        return result

    # 1.5. Pre-flight проверка страны и выходного IP через модуль «Сеть»
    if required_country.strip():
        def check_network() -> dict:
            from desktop.network_service import NetworkService

            svc = network_service or NetworkService()
            adb_path = getattr(probe, "adb_path", None) or getattr(probe, "_adb_path", None)
            adb = AdbClient(adb_path) if isinstance(adb_path, str) and adb_path else None
            verdict = svc.check_scenario_network_preflight(device_id, required_country, adb=adb)
            if not verdict.ok:
                result["network_error"] = verdict.reason
                raise ProbeError(NETWORK_COUNTRY_MISMATCH)
            return {
                "exit_ip": verdict.exit_ip,
                "country_code": verdict.country_code,
                "expected_country": verdict.expected_country,
            }

        net_info = evaluate(STEP_NETWORK_PREFLIGHT, check_network)
        if net_info is None:
            return result
        result["network"] = net_info

    if cancelled():
        return {**result, "status": "cancelled", "step": STEP_ACCOUNT_LOOKUP}

    # 2. Шаг подбора аккаунта
    account: AccountCredentials | None = evaluate(
        STEP_ACCOUNT_LOOKUP,
        lambda: account_credentials if account_credentials is not None else resolve_account(
            device_id,
            mode=mode,
            accounts_pool=accounts_pool,
            login=login,
            password=password,
        ),
    )
    if account is None:
        return result

    result["account"] = account.login

    if cancelled():
        return {**result, "status": "cancelled", "step": STEP_APP_LAUNCH}

    # 3. Шаг запуска приложения или страницы входа
    target_platform = (platform or "browser").strip().lower()
    pkg_name = PLATFORM_PACKAGES.get(target_platform, target_platform)
    browser_pkg: str | None = None

    def launch() -> bool:
        nonlocal browser_pkg
        if target_platform == "browser":
            auth_url = PLATFORM_AUTH_URLS.get(target_platform, "https://accounts.google.com/AddSession")
            has_chrome = probe.package_installed(device_id, package="com.android.chrome", timeout=5.0, expected_transport_id=transport)
            browser_pkg = "com.android.chrome" if has_chrome else None
            probe.open_url(device_id, auth_url, package=browser_pkg, timeout=6.0, expected_transport_id=transport)
        else:
            installed = probe.package_installed(device_id, package=pkg_name, timeout=5.0, expected_transport_id=transport)
            if not installed:
                raise ProbeError(APP_NOT_FOUND)
            probe.launch_app(device_id, pkg_name, timeout=6.0, expected_transport_id=transport)
        return True

    launch_ok = evaluate(STEP_APP_LAUNCH, launch)
    if not launch_ok:
        return result

    if cancelled():
        return {**result, "status": "cancelled", "step": STEP_AUTH}

    # Пауза на отрисовку экрана
    if not _safe_sleep(3.0, cancelled):
        return {**result, "status": "cancelled", "step": STEP_AUTH}

    # 4. Шаг авторизации
    auth_ok = evaluate(
        STEP_AUTH,
        lambda: _perform_auth(probe, device_id, transport, target_platform, account, cancelled),
    )
    if not auth_ok:
        return result

    if cancelled():
        return {**result, "status": "cancelled", "step": STEP_WARMUP}

    # 5. Шаг поведенческого прогрева
    def perform_warmup() -> bool:
        cycles = max(1, min(100, int(duration_cycles)))

        # Если браузер — переходим на стартовую страницу/поисковик для прогрева
        if target_platform == "browser":
            feed_url = PLATFORM_FEED_URLS.get(target_platform, "https://www.google.com")
            probe.open_url(device_id, feed_url, package=browser_pkg, timeout=6.0, expected_transport_id=transport)
            if not _safe_sleep(2.5, cancelled):
                return False

        screen_w, screen_h = _get_screen_dimensions(probe, device_id, transport)

        for i in range(1, cycles + 1):
            if cancelled():
                return False

            # 1. Естественный свайп ленты (80% скролл вниз, 20% наверх)
            scroll_down = random.random() < 0.8
            start_x = random.randint(int(screen_w * 0.4), int(screen_w * 0.65))
            end_x = start_x + random.randint(-40, 40)
            if scroll_down:
                start_y = random.randint(int(screen_h * 0.75), int(screen_h * 0.88))
                end_y = random.randint(int(screen_h * 0.25), int(screen_h * 0.38))
            else:
                start_y = random.randint(int(screen_h * 0.28), int(screen_h * 0.42))
                end_y = random.randint(int(screen_h * 0.75), int(screen_h * 0.88))

            duration = random.randint(250, 500)
            probe.input_swipe(
                device_id,
                start_x,
                start_y,
                end_x,
                end_y,
                duration_ms=duration,
                timeout=4.0,
                expected_transport_id=transport,
            )

            # 2. Человеческая пауза (чтение контента от 2 до 5 секунд)
            pause = random.uniform(2.0, 4.5)
            if not _safe_sleep(pause, cancelled):
                return False

            # 3. Периодический клик на элемент/видео/пост (каждые 3 цикла)
            if i % 3 == 0:
                tap_x = random.randint(int(screen_w * 0.3), int(screen_w * 0.7))
                tap_y = random.randint(int(screen_h * 0.4), int(screen_h * 0.65))
                probe.input_tap(device_id, tap_x, tap_y, timeout=4.0, expected_transport_id=transport)
                if not _safe_sleep(random.uniform(3.0, 6.0), cancelled):
                    return False
                probe.input_key(device_id, 4, timeout=4.0, expected_transport_id=transport)
                _safe_sleep(1.0, cancelled)

            # 4. Для браузера: случайный поисковый запрос (каждые 4 цикла)
            if target_platform == "browser" and i % 4 == 0:
                query = random.choice(SEARCH_TOPICS)
                search_url = f"https://www.google.com/search?q={query.replace(' ', '+')}"
                probe.open_url(device_id, search_url, package=browser_pkg, timeout=6.0, expected_transport_id=transport)
                if not _safe_sleep(random.uniform(2.5, 5.0), cancelled):
                    return False

        return True

    warmup_ok = evaluate(STEP_WARMUP, perform_warmup)
    if cancelled():
        result["status"] = "cancelled"
    elif warmup_ok:
        result["status"] = "succeeded"
    return result
