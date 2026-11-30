"""Сценарий прогрева аккаунтов (браузер, соцсети) с поддержкой одиночного ввода и пула."""

from __future__ import annotations

from dataclasses import dataclass
import json
import os
from pathlib import Path
import random
import re
from threading import Lock
import time
from typing import Callable

from desktop.readiness_scenario import PROBE_FAILED, ProbeError, STEP_TRANSPORT, USB_SESSION_CHANGED
from desktop.readiness_usb_probe import USBReadinessProbe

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

# Платформы и соответствующие пакеты Android
PLATFORM_PACKAGES: dict[str, str] = {
    "browser": "com.android.chrome",
    "youtube": "com.google.android.youtube",
    "telegram": "org.telegram.messenger",
    "vk": "com.vkontakte.android",
    "tiktok": "com.zhiliaoapp.musically",
}

PLATFORM_DEFAULT_URLS: dict[str, str] = {
    "browser": "https://www.google.com",
    "youtube": "https://www.youtube.com",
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
        # Возможно device_id:login:password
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
            # Защита: если одиночный аккаунт уже взят другим телефоном в этой сессии
            if login:
                if _ACTIVE_SINGLE_TARGETS and device_id not in _ACTIVE_SINGLE_TARGETS:
                    raise ProbeError(SINGLE_MODE_MULTIPLE_TARGETS)
                _ACTIVE_SINGLE_TARGETS.add(device_id)
        return AccountCredentials(login=login.strip(), password=password.strip())

    # Режим пула
    pool_path = Path(accounts_pool).expanduser()
    if not pool_path.is_file():
        # Проверяем в текущей рабочей папке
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

        # 1. Проверяем, закреплен ли уже аккаунт за этим устройством
        if device_id in assigned_map:
            cached = assigned_map[device_id]
            return AccountCredentials(
                login=cached.get("login", ""),
                password=cached.get("password", ""),
                extra=cached.get("extra", ""),
            )

        # 2. Читаем файл пула
        lines = pool_path.read_text(encoding="utf-8", errors="replace").splitlines()
        pool_accounts: list[tuple[str | None, AccountCredentials]] = []
        for line in lines:
            target_match, acc_login, acc_pass, acc_extra = _parse_account_line(line)
            if acc_login:
                pool_accounts.append((target_match, AccountCredentials(acc_login, acc_pass, acc_extra)))

        if not pool_accounts:
            raise ProbeError(POOL_EMPTY)

        # 3. Ищем явное сопоставление по device_id / серийнику
        for target_match, creds in pool_accounts:
            if target_match and (target_match == device_id or target_match in device_id):
                assigned_map[device_id] = {"login": creds.login, "password": creds.password, "extra": creds.extra}
                try:
                    assignments_path.write_text(json.dumps(assigned_map, indent=2, ensure_ascii=False), encoding="utf-8")
                except OSError:
                    pass
                return creds

        # 4. Берем первый свободный аккаунт без явной привязки
        already_taken_logins = {entry.get("login") for entry in assigned_map.values()}
        for target_match, creds in pool_accounts:
            if not target_match and creds.login not in already_taken_logins:
                assigned_map[device_id] = {"login": creds.login, "password": creds.password, "extra": creds.extra}
                try:
                    assignments_path.write_text(json.dumps(assigned_map, indent=2, ensure_ascii=False), encoding="utf-8")
                except OSError:
                    pass
                return creds

        # Если не осталось свободных аккаунтов в пуле
        raise ProbeError(ACCOUNT_NOT_ASSIGNED)


def _safe_sleep(seconds: float, cancelled: Callable[[], bool]) -> bool:
    """Выполняет задержку с шагом 0.2с, немедленно прерываясь при cancelled()."""
    end_time = time.monotonic() + seconds
    while time.monotonic() < end_time:
        if cancelled():
            return False
        time.sleep(min(0.2, end_time - time.monotonic()))
    return True


def _extract_edit_text_coords(xml_text: str) -> list[tuple[int, int]]:
    """Извлекает координаты центров EditText полей из XML-дампа uiautomator."""
    coords: list[tuple[int, int]] = []
    # Ищем элементы с class="android.widget.EditText"
    pattern = re.compile(r'<node[^>]*class="[^"]*EditText[^"]*"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"', re.DOTALL)
    for match in pattern.finditer(xml_text):
        x1, y1, x2, y2 = map(int, match.groups())
        coords.append(((x1 + x2) // 2, (y1 + y2) // 2))
    return coords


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
    cancelled: Callable[[], bool],
    on_step: Callable[[dict], None] | None = None,
) -> dict:
    """Выполняет полный цикл прогрева аккаунта на выбранном USB-устройстве."""
    steps = []
    result = {"device_id": device_id, "route": "usb", "steps": steps, "safe_retry": True}

    def evaluate(step: str, action: Callable[[], object]) -> object:
        try:
            value = action()
            code = None
        except ProbeError as exc:
            value, code = None, exc.code
        except Exception:
            value, code = None, PROBE_FAILED

        entry = {"id": step, "status": "failed" if code else "succeeded"}
        if code:
            entry["code"] = code
        steps.append(entry)
        if on_step is not None:
            on_step(entry)
        result.update(step=step, status=entry["status"], code=code, safe_retry=code != USB_SESSION_CHANGED)
        if code is None:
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

    if cancelled():
        return {**result, "status": "cancelled", "step": STEP_ACCOUNT_LOOKUP}

    # 2. Шаг подбора аккаунта (из пула или формы)
    account: AccountCredentials | None = evaluate(
        STEP_ACCOUNT_LOOKUP,
        lambda: resolve_account(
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

    # 3. Шаг запуска приложения или браузера
    target_platform = (platform or "browser").strip().lower()
    pkg_name = PLATFORM_PACKAGES.get(target_platform, target_platform)

    def launch() -> bool:
        if target_platform == "browser":
            url = PLATFORM_DEFAULT_URLS.get(target_platform, "https://www.google.com")
            probe.open_url(device_id, url, package=None, timeout=6.0, expected_transport_id=transport)
        else:
            # Проверяем, установлено ли приложение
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

    # Пауза на отрисовку приложения
    if not _safe_sleep(3.0, cancelled):
        return {**result, "status": "cancelled", "step": STEP_AUTH}

    # 4. Шаг авторизации (если предоставлен логин)
    def perform_auth() -> bool:
        if not account.login:
            # Аккаунт уже авторизован, пропускаем ввод
            return True

        # Пробуем получить дамп экрана для точного поиска полей ввода
        try:
            dump_output = probe.shell(
                device_id,
                ["uiautomator", "dump", "/data/local/tmp/window_dump.xml"],
                timeout=8.0,
                expected_transport_id=transport,
            )
            xml_text = probe.shell(
                device_id,
                ["cat", "/data/local/tmp/window_dump.xml"],
                timeout=5.0,
                expected_transport_id=transport,
            )
            coords = _extract_edit_text_coords(xml_text)
        except Exception:
            coords = []

        if len(coords) >= 2:
            # Тапаем в первое поле и вводим логин
            x1, y1 = coords[0]
            probe.input_tap(device_id, x1, y1, timeout=4.0, expected_transport_id=transport)
            _safe_sleep(0.5, cancelled)
            probe.input_text(device_id, account.login, timeout=4.0, expected_transport_id=transport)

            # Тапаем во второе поле и вводим пароль
            x2, y2 = coords[1]
            probe.input_tap(device_id, x2, y2, timeout=4.0, expected_transport_id=transport)
            _safe_sleep(0.5, cancelled)
            probe.input_text(device_id, account.password, timeout=4.0, expected_transport_id=transport)

            # Нажимаем Enter для отправки формы
            _safe_sleep(0.5, cancelled)
            probe.input_key(device_id, 66, timeout=4.0, expected_transport_id=transport)
        elif len(coords) == 1:
            # Одно поле ввода (например, сначала только логин/телефон)
            x, y = coords[0]
            probe.input_tap(device_id, x, y, timeout=4.0, expected_transport_id=transport)
            _safe_sleep(0.5, cancelled)
            probe.input_text(device_id, account.login, timeout=4.0, expected_transport_id=transport)
            _safe_sleep(0.5, cancelled)
            probe.input_key(device_id, 66, timeout=4.0, expected_transport_id=transport)
        else:
            # Фоллбэк через клавишу TAB и ввод текста
            probe.input_key(device_id, 61, timeout=4.0, expected_transport_id=transport)  # TAB
            _safe_sleep(0.3, cancelled)
            probe.input_text(device_id, account.login, timeout=4.0, expected_transport_id=transport)
            if account.password:
                probe.input_key(device_id, 61, timeout=4.0, expected_transport_id=transport)  # TAB
                _safe_sleep(0.3, cancelled)
                probe.input_text(device_id, account.password, timeout=4.0, expected_transport_id=transport)
                probe.input_key(device_id, 66, timeout=4.0, expected_transport_id=transport)  # ENTER
        return True

    auth_ok = evaluate(STEP_AUTH, perform_auth)
    if not auth_ok:
        return result

    if cancelled():
        return {**result, "status": "cancelled", "step": STEP_WARMUP}

    # 5. Шаг поведенческого прогрева
    def perform_warmup() -> bool:
        cycles = max(1, min(100, int(duration_cycles)))

        for i in range(1, cycles + 1):
            if cancelled():
                raise ProbeError("CANCELLED")

            # 1. Естественный свайп ленты (80% скролл вниз ленты, 20% наверх)
            scroll_down = random.random() < 0.8
            start_x = random.randint(400, 680)
            end_x = start_x + random.randint(-40, 40)
            if scroll_down:
                start_y = random.randint(1200, 1450)
                end_y = random.randint(350, 550)
            else:
                start_y = random.randint(400, 600)
                end_y = random.randint(1200, 1400)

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

            # 2. Человеческая пауза (чтение/просмотр контента от 2 до 5 секунд)
            pause = random.uniform(2.0, 4.5)
            if not _safe_sleep(pause, cancelled):
                raise ProbeError("CANCELLED")

            # 3. Периодический клик на элемент/видео/пост (каждые 3 цикла)
            if i % 3 == 0:
                tap_x = random.randint(300, 750)
                tap_y = random.randint(600, 1000)
                probe.input_tap(device_id, tap_x, tap_y, timeout=4.0, expected_transport_id=transport)
                # Просмотр контента
                if not _safe_sleep(random.uniform(3.0, 6.0), cancelled):
                    raise ProbeError("CANCELLED")
                # Нажатие Back (клавиша 4) для возврата в ленту
                probe.input_key(device_id, 4, timeout=4.0, expected_transport_id=transport)
                _safe_sleep(1.0, cancelled)

            # 4. Для браузера: случайный поисковый запрос (каждые 4 цикла)
            if target_platform == "browser" and i % 4 == 0:
                query = random.choice(SEARCH_TOPICS)
                search_url = f"https://www.google.com/search?q={query.replace(' ', '+')}"
                probe.open_url(device_id, search_url, package=None, timeout=6.0, expected_transport_id=transport)
                if not _safe_sleep(random.uniform(2.5, 5.0), cancelled):
                    raise ProbeError("CANCELLED")

        return True

    try:
        warmup_ok = evaluate(STEP_WARMUP, perform_warmup)
    except ProbeError as exc:
        if exc.code == "CANCELLED":
            return {**result, "status": "cancelled", "step": STEP_WARMUP}
        warmup_ok = False

    if warmup_ok:
        result["status"] = "succeeded"
    elif cancelled():
        result["status"] = "cancelled"
    return result
