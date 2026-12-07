"""Специализированный многодневный прогрев Google-аккаунтов с 2FA, контролем IP, аккаунта и обстановки."""

from __future__ import annotations

from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from datetime import date, datetime, timezone
import json
from pathlib import Path
import random
import re
from tempfile import NamedTemporaryFile
import time
from time import monotonic
from typing import TYPE_CHECKING, Callable

from desktop.account_warmup import (
    ACCOUNT_NOT_ASSIGNED,
    NETWORK_COUNTRY_MISMATCH,
    STEP_ACCOUNT_LOOKUP,
    STEP_APP_LAUNCH,
    STEP_AUTH,
    STEP_NETWORK_PREFLIGHT,
    STEP_WARMUP,
    AccountCredentials,
    _extract_content_edit_texts,
    _find_action_button,
    _get_screen_dimensions,
    _safe_sleep,
)
from desktop.adb_client import AdbClient
from desktop.file_lock import ReadinessBusyError, claim_file_lock
from desktop.link_storage import get_default_storage_dir
from desktop.readiness_scenario import PROBE_FAILED, ProbeError, STEP_TRANSPORT, USB_SESSION_CHANGED
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.vault_store import ACCOUNT_FOLDERS, VaultError, VaultStore
from desktop.warmup_helpers import (
    TelegramNotifier,
    detect_other_google_emails,
    extract_totp_secret,
    generate_totp_code,
    parse_google_accounts,
)

if TYPE_CHECKING:
    from desktop.network_service import NetworkService

STEP_PLAN_CHECK = "plan_check"
STEP_ENV_CHECK = "env_check"
STEP_ENV_SETUP = "env_setup"

ENV_MISMATCH = "ENV_MISMATCH"
WARMUP_DAY_COOLDOWN = "WARMUP_DAY_COOLDOWN"
WARMUP_REGION_LOCKED = "WARMUP_REGION_LOCKED"
WARMUP_DEVICE_MISMATCH = "WARMUP_DEVICE_MISMATCH"
AUTH_NOT_CONFIRMED = "AUTH_NOT_CONFIRMED"
AUTH_2FA_REQUIRED = "AUTH_2FA_REQUIRED"
ACCOUNT_MISMATCH = "ACCOUNT_MISMATCH"


_2FA_KEYWORDS = (
    "2-step verification",
    "authenticator",
    "google authenticator",
    "enter code",
    "enter the 6-digit code",
    "6-digit code",
    "двухэтапная аутентификация",
    "код подтверждения",
    "введите код",
    "приложение google authenticator",
)

_PASSWORD_KEYWORDS = (
    "enter your password",
    "введите пароль",
    "пароль",
    "password",
)

_CONSENT_BUTTONS = (
    "I agree",
    "Принимаю",
    "Accept",
    "More",
    "Ещё",
    "Skip",
    "Пропустить",
    "Yes, I'm in",
    "Да",
)


@dataclass(frozen=True)
class RegionProfile:
    code: str
    timezone: str
    allowed_timezones: tuple[str, ...]
    locale: str
    hl: str
    gl: str
    ceid: str
    search_topics: tuple[str, ...]
    maps_query: str


REGION_PROFILES: dict[str, RegionProfile] = {
    "US": RegionProfile(
        code="US",
        timezone="America/New_York",
        allowed_timezones=(
            "America/New_York",
            "America/Chicago",
            "America/Denver",
            "America/Los_Angeles",
            "America/Phoenix",
            "US/Eastern",
            "US/Central",
            "US/Mountain",
            "US/Pacific",
        ),
        locale="en-US",
        hl="en",
        gl="us",
        ceid="US:en",
        search_topics=(
            "weather in New York today",
            "NBA highlights",
            "best coffee shops near me",
            "tech news 2026",
            "apple iphone review",
            "nfl schedule this week",
            "top movies on streaming",
            "easy healthy dinner recipes",
        ),
        maps_query="coffee+near+New+York",
    ),
    "BG": RegionProfile(
        code="BG",
        timezone="Europe/Sofia",
        allowed_timezones=("Europe/Sofia", "EET"),
        locale="bg-BG",
        hl="bg",
        gl="bg",
        ceid="BG:bg",
        search_topics=(
            "времето в София днес",
            "новини технологии 2026",
            "рецепти за вечеря",
            "футбол класиране",
            "интересни филми",
            "кафенета в центъра на София",
        ),
        maps_query="кафе+София",
    ),
    "DE": RegionProfile(
        code="DE",
        timezone="Europe/Berlin",
        allowed_timezones=("Europe/Berlin", "Europe/Busingen", "CET", "CEST"),
        locale="de-DE",
        hl="de",
        gl="de",
        ceid="DE:de",
        search_topics=(
            "Wetter in Berlin heute",
            "Bundesliga Ergebnisse",
            "beste Cafes in der Naehe",
            "Technik News 2026",
            "schnelle Abendessen Rezepte",
            "neue Filme diese Woche",
        ),
        maps_query="Kaffee+Berlin",
    ),
    "NL": RegionProfile(
        code="NL",
        timezone="Europe/Amsterdam",
        allowed_timezones=("Europe/Amsterdam", "CET", "CEST"),
        locale="nl-NL",
        hl="nl",
        gl="nl",
        ceid="NL:nl",
        search_topics=(
            "weer in Amsterdam vandaag",
            "Eredivisie uitslagen",
            "leuke koffietentjes in de buurt",
            "technologie nieuws 2026",
            "makkelijke recepten avondeten",
        ),
        maps_query="koffie+Amsterdam",
    ),
    "GB": RegionProfile(
        code="GB",
        timezone="Europe/London",
        allowed_timezones=("Europe/London", "GMT", "BST"),
        locale="en-GB",
        hl="en",
        gl="gb",
        ceid="GB:en",
        search_topics=(
            "weather in London today",
            "Premier League highlights",
            "best coffee shops near me",
            "UK tech news 2026",
            "quick dinner recipes",
        ),
        maps_query="coffee+London",
    ),
    "FR": RegionProfile(
        code="FR",
        timezone="Europe/Paris",
        allowed_timezones=("Europe/Paris", "CET", "CEST"),
        locale="fr-FR",
        hl="fr",
        gl="fr",
        ceid="FR:fr",
        search_topics=(
            "meteo Paris aujourd hui",
            "actualites technologie 2026",
            "meilleurs cafes a proximite",
            "recettes faciles diner",
            "Ligue 1 resultats",
        ),
        maps_query="cafe+Paris",
    ),
    "PL": RegionProfile(
        code="PL",
        timezone="Europe/Warsaw",
        allowed_timezones=("Europe/Warsaw", "CET", "CEST"),
        locale="pl-PL",
        hl="pl",
        gl="pl",
        ceid="PL:pl",
        search_topics=(
            "pogoda Warszawa dzisiaj",
            "wiadomosci technologiczne 2026",
            "najlepsza kawa w okolicy",
            "proste przepisy na obiad",
            "Ekstraklasa wyniki",
        ),
        maps_query="kawa+Warszawa",
    ),
    "TR": RegionProfile(
        code="TR",
        timezone="Europe/Istanbul",
        allowed_timezones=("Europe/Istanbul", "TRT"),
        locale="tr-TR",
        hl="tr",
        gl="tr",
        ceid="TR:tr",
        search_topics=(
            "Istanbul hava durumu",
            "teknoloji haberleri 2026",
            "yakinlardaki kahve dukkanlari",
            "pratik aksam yemegi tarifleri",
            "Super Lig sonuclari",
        ),
        maps_query="kahve+Istanbul",
    ),
    "CA": RegionProfile(
        code="CA",
        timezone="America/Toronto",
        allowed_timezones=(
            "America/Toronto",
            "America/Vancouver",
            "America/Edmonton",
            "America/Winnipeg",
            "America/Halifax",
            "Canada/Eastern",
            "Canada/Pacific",
        ),
        locale="en-CA",
        hl="en",
        gl="ca",
        ceid="CA:en",
        search_topics=(
            "weather in Toronto today",
            "NHL highlights tonight",
            "best coffee shops near me",
            "Canada tech news 2026",
            "easy weeknight dinner recipes",
        ),
        maps_query="coffee+Toronto",
    ),
}


@dataclass(frozen=True)
class DayWarmupRule:
    day: int
    phase: str
    search_count: int
    scroll_cycles: int
    visit_news: bool
    visit_youtube: bool
    visit_maps: bool
    require_login_flow: bool


def get_day_rule(day: int, target_days: int) -> DayWarmupRule:
    """Возвращает правила активности для конкретного дня прогрева (1..target_days)."""
    clamped_day = max(1, min(day, max(1, target_days)))
    if clamped_day == 1:
        return DayWarmupRule(
            day=1,
            phase="day1_init",
            search_count=2,
            scroll_cycles=2,
            visit_news=False,
            visit_youtube=False,
            visit_maps=False,
            require_login_flow=True,
        )
    if clamped_day <= 3:
        return DayWarmupRule(
            day=clamped_day,
            phase="search_and_news",
            search_count=4,
            scroll_cycles=4,
            visit_news=True,
            visit_youtube=False,
            visit_maps=False,
            require_login_flow=False,
        )
    if clamped_day <= 5:
        return DayWarmupRule(
            day=clamped_day,
            phase="multi_service",
            search_count=4,
            scroll_cycles=5,
            visit_news=True,
            visit_youtube=True,
            visit_maps=True,
            require_login_flow=False,
        )
    return DayWarmupRule(
        day=clamped_day,
        phase="trust_building",
        search_count=6,
        scroll_cycles=6,
        visit_news=True,
        visit_youtube=True,
        visit_maps=True,
        require_login_flow=False,
    )


class WarmupPlanStoreError(RuntimeError):
    """The saved multi-day plan cannot safely be read or changed."""


class GoogleWarmupPlanStore:
    """Хранит состояние многодневного прогрева Google-аккаунтов."""

    def __init__(self, path: str | Path | None = None) -> None:
        self._path = (
            Path(path).expanduser()
            if path is not None
            else get_default_storage_dir() / "google_warmup_plans.json"
        )

    def _read_all(self) -> dict[str, dict]:
        try:
            data = json.loads(self._path.read_text(encoding="utf-8"))
        except FileNotFoundError:
            return {}
        except (OSError, ValueError, RecursionError):
            raise WarmupPlanStoreError("Не удалось прочитать сохранённые многодневные планы.") from None
        if not isinstance(data, dict) or any(not isinstance(plan, dict) for plan in data.values()):
            raise WarmupPlanStoreError("Формат сохранённых многодневных планов не распознан.")
        return data

    @contextmanager
    def _edit(self):
        try:
            self._path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            deadline = monotonic() + 2.0
            with ExitStack() as owner:
                while True:
                    try:
                        owner.enter_context(claim_file_lock(self._path.with_suffix(".lock")))
                        break
                    except ReadinessBusyError:
                        if monotonic() >= deadline:
                            raise
                        time.sleep(0.025)
                yield self._read_all()
        except (ReadinessBusyError, OSError):
            raise WarmupPlanStoreError("Не удалось сохранить многодневный план. Повторите позже.") from None

    def _write_all(self, data: dict[str, dict]) -> None:
        with NamedTemporaryFile(mode="w", dir=self._path.parent, encoding="utf-8", delete=False) as file:
            tmp = Path(file.name)
            try:
                json.dump(data, file, indent=2, ensure_ascii=False)
                file.close()
                tmp.replace(self._path)
            finally:
                tmp.unlink(missing_ok=True)

    def get(self, account_entry_id: str) -> dict | None:
        return self._read_all().get(account_entry_id)

    def unfinished(self) -> list[dict]:
        rows = []
        for account, plan in self._read_all().items():
            if plan.get("status") == "completed":
                continue
            completed, total = plan.get("completed_days"), plan.get("target_days")
            device = plan.get("device_id")
            if (not account or not isinstance(device, str) or not device
                    or type(completed) is not int or type(total) is not int or completed < 0 or total <= 0):
                raise WarmupPlanStoreError("Сохранённый многодневный план содержит некорректные данные.")
            if completed < total:
                rows.append({**plan, "account_entry_id": account})
        return rows

    def prepare_session(
        self,
        account_entry_id: str,
        *,
        device_id: str,
        region: str,
        target_days: int,
        force_session: bool = False,
        today: str | None = None,
    ) -> tuple[int, DayWarmupRule, bool]:
        """Проверяет правила отлеги и возвращает (current_day, rule, already_completed)."""
        today_str = today or date.today().isoformat()
        with self._edit() as all_plans:
            plan = all_plans.get(account_entry_id)
            if plan is None:
                plan = {
                    "account_entry_id": account_entry_id,
                    "region": region,
                    "device_id": device_id,
                    "target_days": target_days,
                    "completed_days": 0,
                    "last_session_date": "",
                    "last_session_at": "",
                    "status": "active",
                    "history": [],
                }
                all_plans[account_entry_id] = plan
                self._write_all(all_plans)
                return 1, get_day_rule(1, target_days), False

            completed = int(plan.get("completed_days", 0))
            if completed > 0:
                if plan.get("region") and plan["region"] != region:
                    raise ProbeError(WARMUP_REGION_LOCKED)
                if plan.get("device_id") and plan["device_id"] != device_id:
                    raise ProbeError(WARMUP_DEVICE_MISMATCH)

            if completed >= target_days:
                return target_days, get_day_rule(target_days, target_days), True

            if not force_session and plan.get("last_session_date") == today_str:
                raise ProbeError(WARMUP_DAY_COOLDOWN)

            next_day = completed + 1
            return next_day, get_day_rule(next_day, target_days), False

    def record_session(
        self,
        account_entry_id: str,
        *,
        device_id: str,
        region: str,
        target_days: int,
        day: int,
        phase: str,
        already_completed: bool,
        today: str | None = None,
    ) -> dict:
        today_str = today or date.today().isoformat()
        now_iso = datetime.now(timezone.utc).isoformat()
        with self._edit() as all_plans:
            plan = all_plans.get(account_entry_id) or {
                "account_entry_id": account_entry_id,
                "region": region,
                "device_id": device_id,
                "target_days": target_days,
                "completed_days": 0,
                "history": [],
            }
            plan["region"] = region
            plan["device_id"] = device_id
            plan["target_days"] = target_days
            if not already_completed:
                plan["completed_days"] = max(int(plan.get("completed_days", 0)), day)
            plan["last_session_date"] = today_str
            plan["last_session_at"] = now_iso
            plan["status"] = "completed" if plan["completed_days"] >= target_days else "active"
            history = list(plan.get("history") or [])
            history.append({"day": day, "date": today_str, "phase": phase, "at": now_iso})
            plan["history"] = history[-60:]
            all_plans[account_entry_id] = plan
            self._write_all(all_plans)
            return dict(plan)


def _normalize_locale(value: str) -> str:
    return value.strip().replace("_", "-").lower()


def _locale_matches(locale: str, profile: RegionProfile) -> bool:
    primary = _normalize_locale(locale).split(",")[0].strip()
    if not primary or primary == "null":
        return False
    expected_lang = profile.locale.split("-")[0].lower()
    return primary == profile.locale.lower() or primary.startswith(f"{expected_lang}-")


def _read_device_env(
    probe: USBReadinessProbe, device_id: str, transport: str,
) -> tuple[str, str]:
    """Читает (timezone, locale) телефона по USB."""
    tz = probe.shell(
        device_id, ["getprop", "persist.sys.timezone"], timeout=4.0, expected_transport_id=transport,
    )
    sys_locale = probe.shell(
        device_id, ["settings", "get", "system", "system_locales"], timeout=4.0, expected_transport_id=transport,
    )
    locale = sys_locale.strip() if isinstance(sys_locale, str) else ""
    if not locale or locale.lower() == "null":
        prop_locale = probe.shell(
            device_id, ["getprop", "persist.sys.locale"], timeout=4.0, expected_transport_id=transport,
        )
        locale = prop_locale.strip() if isinstance(prop_locale, str) else ""
    if not locale:
        prod_locale = probe.shell(
            device_id, ["getprop", "ro.product.locale"], timeout=4.0, expected_transport_id=transport,
        )
        locale = prod_locale.strip() if isinstance(prod_locale, str) else ""
    return (
        tz.strip() if isinstance(tz, str) else "",
        locale,
    )


def _check_and_align_environment(
    probe: USBReadinessProbe,
    device_id: str,
    transport: str,
    profile: RegionProfile,
    *,
    strict_env: bool,
) -> dict[str, object]:
    """Проверяет и автоматически выравнивает часовой пояс, локаль и формат времени под регион."""
    tz, locale = _read_device_env(probe, device_id, transport)
    tz_ok = tz in profile.allowed_timezones
    locale_ok = _locale_matches(locale, profile)
    changed = False

    if not tz_ok:
        try:
            probe.shell(
                device_id,
                ["settings", "put", "global", "auto_time_zone", "0"],
                timeout=4.0,
                expected_transport_id=transport,
            )
            probe.shell(
                device_id,
                ["cmd", "alarm", "set-timezone", profile.timezone],
                timeout=4.0,
                expected_transport_id=transport,
            )
            changed = True
        except ProbeError:
            pass

    if not locale_ok:
        try:
            probe.shell(
                device_id,
                ["settings", "put", "system", "system_locales", profile.locale],
                timeout=4.0,
                expected_transport_id=transport,
            )
            changed = True
        except ProbeError:
            pass

    time_fmt = "12" if profile.code in ("US", "CA") else "24"
    try:
        probe.shell(
            device_id,
            ["settings", "put", "system", "time_12_24", time_fmt],
            timeout=4.0,
            expected_transport_id=transport,
        )
    except ProbeError:
        pass

    if changed:
        tz, locale = _read_device_env(probe, device_id, transport)
        tz_ok = tz in profile.allowed_timezones
        locale_ok = _locale_matches(locale, profile)

    if strict_env and (not tz_ok or not locale_ok):
        raise ProbeError(ENV_MISMATCH)

    return {
        "timezone": tz,
        "timezone_ok": tz_ok,
        "locale": locale,
        "locale_ok": locale_ok,
        "time_format": time_fmt,
        "target_region": profile.code,
    }


def _dump_ui(probe: USBReadinessProbe, device_id: str, transport: str) -> str:
    """Снимает XML-дамп текущего экрана через uiautomator."""
    try:
        probe.shell(
            device_id,
            ["uiautomator", "dump", "/data/local/tmp/window_dump.xml"],
            timeout=6.0,
            expected_transport_id=transport,
        )
        raw = probe.shell(
            device_id,
            ["cat", "/data/local/tmp/window_dump.xml"],
            timeout=4.0,
            expected_transport_id=transport,
        )
        return raw if isinstance(raw, str) else ""
    except Exception:
        return ""


def _get_google_accounts(probe: USBReadinessProbe, device_id: str, transport: str) -> list[str]:
    try:
        out = probe.shell(
            device_id, ["dumpsys", "account"], timeout=5.0, expected_transport_id=transport,
        )
        return parse_google_accounts(out)
    except Exception:
        return []


def _has_google_account(accounts: list[str], target_email: str) -> bool:
    target_norm = target_email.strip().lower()
    return any(acc.lower() == target_norm for acc in accounts)


def _perform_google_sign_in(
    probe: USBReadinessProbe,
    device_id: str,
    transport: str,
    account: AccountCredentials,
    *,
    totp_secret: str | None,
    auth_route: str,
    notifier: TelegramNotifier,
    cancelled: Callable[[], bool],
) -> bool:
    """Выполняет вход в Google-аккаунт с поддержкой 2FA TOTP и проверкой результата."""
    if not account.login:
        return True

    existing_accounts = _get_google_accounts(probe, device_id, transport)
    if _has_google_account(existing_accounts, account.login):
        return True

    if existing_accounts:
        notifier.send(
            f"⚠️ [{device_id}] На телефоне уже есть другие Google-аккаунты: "
            f"{', '.join(existing_accounts)}. Добавляю целевой {account.login}."
        )

    screen_w, screen_h = _get_screen_dimensions(probe, device_id, transport)

    # Запуск экрана добавления Google-аккаунта
    if auth_route == "android_settings":
        probe.shell(
            device_id,
            ["am", "start", "-a", "android.settings.ADD_ACCOUNT_SETTINGS", "--esa", "account_types", "com.google"],
            timeout=6.0,
            expected_transport_id=transport,
        )
    else:
        has_chrome = probe.package_installed(
            device_id, package="com.android.chrome", timeout=5.0, expected_transport_id=transport,
        )
        pkg = "com.android.chrome" if has_chrome else None
        probe.open_url(
            device_id, "https://accounts.google.com/AddSession", package=pkg, timeout=6.0, expected_transport_id=transport,
        )

    if not _safe_sleep(3.5, cancelled):
        return False

    # --- Этап 1: Ввод Email ---
    xml_email = _dump_ui(probe, device_id, transport)
    fields = _extract_content_edit_texts(xml_email)
    if fields:
        probe.input_tap(device_id, fields[0][0], fields[0][1], timeout=4.0, expected_transport_id=transport)
    elif "com.google.android.gms" in xml_email or "WebView" in xml_email:
        probe.input_tap(device_id, screen_w // 2, int(screen_h * 0.34), timeout=4.0, expected_transport_id=transport)
    else:
        probe.input_key(device_id, 61, timeout=4.0, expected_transport_id=transport)

    if not _safe_sleep(0.6, cancelled):
        return False
    probe.input_text(device_id, account.login, timeout=5.0, expected_transport_id=transport)
    if not _safe_sleep(0.6, cancelled):
        return False

    next_btn = _find_action_button(xml_email, ("Далее", "Next", "Продолжить", "Continue"))
    if next_btn:
        probe.input_tap(device_id, next_btn[0], next_btn[1], timeout=4.0, expected_transport_id=transport)
    elif "com.google.android.gms" in xml_email:
        probe.input_tap(device_id, int(screen_w * 0.82), int(screen_h * 0.96), timeout=4.0, expected_transport_id=transport)
    else:
        probe.input_key(device_id, 66, timeout=4.0, expected_transport_id=transport)

    if not _safe_sleep(3.5, cancelled):
        return False

    # --- Этап 2: Ввод пароля ---
    if account.password:
        xml_pass = _dump_ui(probe, device_id, transport)
        pass_fields = _extract_content_edit_texts(xml_pass)
        if pass_fields:
            probe.input_tap(device_id, pass_fields[0][0], pass_fields[0][1], timeout=4.0, expected_transport_id=transport)
        elif any(kw in xml_pass.lower() for kw in _PASSWORD_KEYWORDS) or "com.google.android.gms" in xml_pass:
            probe.input_tap(device_id, screen_w // 2, int(screen_h * 0.36), timeout=4.0, expected_transport_id=transport)
        else:
            probe.input_key(device_id, 61, timeout=4.0, expected_transport_id=transport)

        if not _safe_sleep(0.6, cancelled):
            return False
        probe.input_text(device_id, account.password, timeout=5.0, expected_transport_id=transport)
        if not _safe_sleep(0.6, cancelled):
            return False

        pass_btn = _find_action_button(xml_pass, ("Далее", "Next", "Войти", "Sign in", "Продолжить"))
        if pass_btn:
            probe.input_tap(device_id, pass_btn[0], pass_btn[1], timeout=4.0, expected_transport_id=transport)
        elif "com.google.android.gms" in xml_pass:
            probe.input_tap(device_id, int(screen_w * 0.82), int(screen_h * 0.96), timeout=4.0, expected_transport_id=transport)
        else:
            probe.input_key(device_id, 66, timeout=4.0, expected_transport_id=transport)

        if not _safe_sleep(4.0, cancelled):
            return False

    # --- Этап 3: Проверка 2FA (TOTP) ---
    xml_after = _dump_ui(probe, device_id, transport)
    if any(kw in xml_after.lower() for kw in _2FA_KEYWORDS):
        if totp_secret:
            code = generate_totp_code(totp_secret)
            code_fields = _extract_content_edit_texts(xml_after)
            if code_fields:
                probe.input_tap(device_id, code_fields[0][0], code_fields[0][1], timeout=4.0, expected_transport_id=transport)
            else:
                probe.input_tap(device_id, screen_w // 2, int(screen_h * 0.38), timeout=4.0, expected_transport_id=transport)
            if not _safe_sleep(0.5, cancelled):
                return False
            probe.input_text(device_id, code, timeout=4.0, expected_transport_id=transport)
            if not _safe_sleep(0.5, cancelled):
                return False
            btn_2fa = _find_action_button(xml_after, ("Далее", "Next", "Подтвердить", "Verify"))
            if btn_2fa:
                probe.input_tap(device_id, btn_2fa[0], btn_2fa[1], timeout=4.0, expected_transport_id=transport)
            else:
                probe.input_key(device_id, 66, timeout=4.0, expected_transport_id=transport)
            if not _safe_sleep(4.0, cancelled):
                return False
        else:
            notifier.send(
                f"🔐 [{device_id}] Запрошен код 2FA для {account.login}, но 32-символьный ключ "
                "не найден в заметках Хранилища. Ожидаю 90 сек для ручного подтверждения..."
            )
            deadline_2fa = time.monotonic() + 90.0
            confirmed_2fa = False
            while time.monotonic() < deadline_2fa:
                if cancelled():
                    return False
                if _has_google_account(_get_google_accounts(probe, device_id, transport), account.login):
                    confirmed_2fa = True
                    break
                if not _safe_sleep(5.0, cancelled):
                    return False
            if not confirmed_2fa:
                raise ProbeError(AUTH_2FA_REQUIRED)

    # --- Этап 4: Принятие соглашений Google ---
    for _ in range(3):
        if cancelled():
            return False
        xml_consent = _dump_ui(probe, device_id, transport)
        consent_btn = _find_action_button(xml_consent, _CONSENT_BUTTONS)
        if not consent_btn:
            break
        probe.input_tap(device_id, consent_btn[0], consent_btn[1], timeout=4.0, expected_transport_id=transport)
        if not _safe_sleep(2.5, cancelled):
            return False

    # --- Этап 5: Строгая проверка, что целевой аккаунт действительно вошёл ---
    if auth_route == "android_settings":
        final_accounts = _get_google_accounts(probe, device_id, transport)
        if not _has_google_account(final_accounts, account.login):
            notifier.send(
                f"🚨 [{device_id}] Не удалось подтвердить вход в Google-аккаунт {account.login} "
                f"(текущие аккаунты на телефоне: {', '.join(final_accounts) or 'нет'})."
            )
            raise ProbeError(AUTH_NOT_CONFIRMED)
    else:
        probe.open_url(
            device_id, "https://myaccount.google.com/", package="com.android.chrome", timeout=6.0, expected_transport_id=transport,
        )
        if not _safe_sleep(3.0, cancelled):
            return False
        xml_verify = _dump_ui(probe, device_id, transport)
        wrong_emails = detect_other_google_emails(xml_verify, account.login)
        if wrong_emails and account.login.lower() not in xml_verify.lower():
            notifier.send(
                f"🚨 [{device_id}] В браузере активен другой аккаунт ({', '.join(wrong_emails)}) "
                f"вместо {account.login}."
            )
            raise ProbeError(ACCOUNT_MISMATCH)
    return True


def run_phone_geo_setup(
    probe: USBReadinessProbe,
    device_id: str,
    *,
    region: str = "US",
    check_network: bool = False,
    network_service: NetworkService | None = None,
    cancelled: Callable[[], bool],
    on_step: Callable[[dict], None] | None = None,
) -> dict:
    """Настраивает часовой пояс, язык (локаль) и формат времени телефона под выбранное гео."""
    if cancelled():
        return {"device_id": device_id, "route": "usb", "status": "cancelled", "safe_retry": True}

    clean_region = (region or "US").strip().upper()
    profile = REGION_PROFILES.get(clean_region)
    if profile is None:
        return {"device_id": device_id, "route": "usb", "status": "failed", "code": PROBE_FAILED, "safe_retry": True}

    steps: list[dict] = []
    result: dict = {"device_id": device_id, "route": "usb", "steps": steps, "safe_retry": True}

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
        result.update(
            step=step,
            status=status,
            code=code,
            safe_retry=code not in {USB_SESSION_CHANGED, "INPUT_OUTCOME_UNKNOWN"},
        )
        if status == "succeeded":
            result["last_ok_step"] = step
        return value

    def check_transport() -> str:
        transport_id = probe.check_transport(device_id, timeout=3.0).transport_id
        if not transport_id:
            raise ProbeError(PROBE_FAILED)
        return transport_id

    transport = evaluate(STEP_TRANSPORT, check_transport)
    if transport is None:
        return result

    env_info = evaluate(
        STEP_ENV_SETUP,
        lambda: _check_and_align_environment(
            probe, device_id, transport, profile, strict_env=True,
        ),
    )
    if env_info is None:
        return result

    if check_network:
        def verify_ip() -> dict:
            from desktop.network_service import NetworkService

            svc = network_service or NetworkService()
            adb_path = getattr(probe, "adb_path", None) or getattr(probe, "_adb_path", None)
            adb = AdbClient(adb_path) if isinstance(adb_path, str) and adb_path else None
            verdict = svc.check_scenario_network_preflight(device_id, profile.code, adb=adb)
            if not verdict.ok:
                raise ProbeError(NETWORK_COUNTRY_MISMATCH)
            return {"country_code": verdict.country_code}

        if evaluate(STEP_NETWORK_PREFLIGHT, verify_ip) is None:
            return result

    result["status"] = "succeeded"
    return result


def run_google_warmup(
    probe: USBReadinessProbe,
    device_id: str,
    *,
    account_entry_id: str,
    region: str = "US",
    target_days: int = 7,
    session_minutes: int = 5,
    auth_route: str = "android_settings",
    strict_env: bool = True,
    force_session: bool = False,
    tg_notify: bool = False,
    network_service: NetworkService | None = None,
    plan_store: GoogleWarmupPlanStore | None = None,
    notifier: TelegramNotifier | None = None,
    cancelled: Callable[[], bool],
    on_step: Callable[[dict], None] | None = None,
) -> dict:
    """Многодневный прогрев Google-аккаунта с контролем IP, аккаунта, 2FA и уведомлениями в Telegram."""
    if cancelled():
        return {"device_id": device_id, "route": "usb", "status": "cancelled", "safe_retry": True}

    clean_region = (region or "US").strip().upper()
    profile = REGION_PROFILES.get(clean_region)
    if profile is None:
        return {"device_id": device_id, "route": "usb", "status": "failed", "code": PROBE_FAILED, "safe_retry": True}

    days_goal = max(1, min(30, int(target_days)))
    minutes_goal = max(1, min(60, int(session_minutes)))
    clean_auth_route = (auth_route or "android_settings").strip().lower()
    plans = plan_store or GoogleWarmupPlanStore()
    tg = notifier if notifier is not None else TelegramNotifier(enabled=tg_notify)
    steps: list[dict] = []
    result: dict = {"device_id": device_id, "route": "usb", "steps": steps, "safe_retry": True}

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
        result.update(
            step=step,
            status=status,
            code=code,
            safe_retry=code not in {USB_SESSION_CHANGED, "INPUT_OUTCOME_UNKNOWN"},
        )
        if status == "succeeded":
            result["last_ok_step"] = step
        return value

    # 1. Проверка USB-транспорта
    def check_transport() -> str:
        transport_id = probe.check_transport(device_id, timeout=3.0).transport_id
        if not transport_id:
            raise ProbeError(PROBE_FAILED)
        return transport_id

    transport = evaluate(STEP_TRANSPORT, check_transport)
    if transport is None:
        return result

    # 2. Получение аккаунта и 2FA-ключа из Хранилища
    totp_secret: str | None = None

    def load_vault_account() -> AccountCredentials:
        nonlocal totp_secret
        try:
            entry = VaultStore().get(account_entry_id)
        except VaultError:
            entry = None
        if entry is None or entry.folder not in ACCOUNT_FOLDERS or not entry.login:
            raise ProbeError(ACCOUNT_NOT_ASSIGNED)
        totp_secret = extract_totp_secret(entry.notes)
        return AccountCredentials(entry.login, entry.password)

    account: AccountCredentials | None = evaluate(STEP_ACCOUNT_LOOKUP, load_vault_account)
    if account is None:
        return result

    # 3. Проверка правил многодневной отлеги (план прогрева)
    plan_info = evaluate(
        STEP_PLAN_CHECK,
        lambda: plans.prepare_session(
            account_entry_id,
            device_id=device_id,
            region=profile.code,
            target_days=days_goal,
            force_session=force_session,
        ),
    )
    if plan_info is None:
        return result
    current_day, rule, already_completed = plan_info

    # 4. Начальная проверка выходного IP и страны в модуле «Сеть»
    def check_network_once(*, max_age_seconds: int = 300) -> dict:
        from desktop.network_service import NetworkService

        svc = network_service or NetworkService()
        adb_path = getattr(probe, "adb_path", None) or getattr(probe, "_adb_path", None)
        adb = AdbClient(adb_path) if isinstance(adb_path, str) and adb_path else None
        verdict = svc.check_scenario_network_preflight(
            device_id, profile.code, adb=adb, max_age_seconds=max_age_seconds,
        )
        if not verdict.ok:
            raise ProbeError(NETWORK_COUNTRY_MISMATCH)
        return {"country_code": verdict.country_code}

    if evaluate(STEP_NETWORK_PREFLIGHT, check_network_once) is None:
        tg.send(f"🚨 [{device_id}] Прогрев {profile.code} не запущен: страна IP не соответствует {profile.code}.")
        return result

    # 5. Проверка и выравнивание обстановки телефона (часовой пояс + локаль + формат времени)
    env_info = evaluate(
        STEP_ENV_CHECK,
        lambda: _check_and_align_environment(
            probe, device_id, transport, profile, strict_env=strict_env,
        ),
    )
    if env_info is None:
        tg.send(f"🚨 [{device_id}] Ошибка обстановки телефона для региона {profile.code} (ENV_MISMATCH).")
        return result

    tg.send(
        f"▶️ [{device_id}] Старт прогрева Google ({profile.code}) — "
        f"День {current_day}/{days_goal} ({rule.phase}), ~{minutes_goal} мин."
    )

    # 6. Запуск Chrome или Настроек и 7. Авторизация с подтверждением аккаунта
    browser_pkg: str | None = None

    def launch_and_check() -> bool:
        nonlocal browser_pkg
        has_chrome = probe.package_installed(
            device_id, package="com.android.chrome", timeout=5.0, expected_transport_id=transport,
        )
        browser_pkg = "com.android.chrome" if has_chrome else None
        return True

    if not evaluate(STEP_APP_LAUNCH, launch_and_check):
        return result

    if not evaluate(
        STEP_AUTH,
        lambda: _perform_google_sign_in(
            probe,
            device_id,
            transport,
            account,
            totp_secret=totp_secret,
            auth_route=clean_auth_route,
            notifier=tg,
            cancelled=cancelled,
        ),
    ):
        return result

    # 8. Постоянный контроль IP и активного аккаунта во время прогрева
    def guard_ip_and_account() -> None:
        # 8.1 Контроль IP (с ситуативной паузой на восстановление при сбое)
        ip_ok = False
        for attempt in range(3):
            if cancelled():
                return
            try:
                check_network_once(max_age_seconds=45)
                ip_ok = True
                if attempt > 0:
                    tg.send(f"✅ [{device_id}] IP ({profile.code}) восстановлен, продолжаю прогрев.")
                break
            except ProbeError:
                if attempt == 0:
                    tg.send(
                        f"⚠️ [{device_id}] Сбой/смена IP во время прогрева ({profile.code}). "
                        "Ставлю на паузу 15 сек и жду восстановления..."
                    )
                if not _safe_sleep(15.0, cancelled):
                    return
        if not ip_ok:
            tg.send(f"🛑 [{device_id}] IP ({profile.code}) не восстановился. Останавливаю прогрев.")
            raise ProbeError(NETWORK_COUNTRY_MISMATCH)

        # 8.2 Контроль активного аккаунта (не пускаем в левый аккаунт)
        if clean_auth_route == "android_settings":
            sys_accounts = _get_google_accounts(probe, device_id, transport)
            if not _has_google_account(sys_accounts, account.login):
                tg.send(f"🚨 [{device_id}] Целевой аккаунт {account.login} пропал с устройства!")
                raise ProbeError(ACCOUNT_MISMATCH)
        xml_now = _dump_ui(probe, device_id, transport)
        wrong_emails = detect_other_google_emails(xml_now, account.login)
        if wrong_emails and account.login.lower() not in xml_now.lower():
            tg.send(
                f"🚨 [{device_id}] Обнаружен чужой аккаунт ({', '.join(wrong_emails)}) "
                f"вместо {account.login}. Останавливаю прогрев."
            )
            raise ProbeError(ACCOUNT_MISMATCH)

    # 9. Длительный многофазный прогрев на session_minutes минут
    def perform_heavy_day_warmup() -> bool:
        screen_w, screen_h = _get_screen_dimensions(probe, device_id, transport)
        session_deadline = time.monotonic() + minutes_goal * 60.0
        topics = list(profile.search_topics)
        random.shuffle(topics)
        topic_idx = 0

        while True:
            if cancelled():
                return False

            guard_ip_and_account()
            if cancelled():
                return False

            # Фаза А: Поиск в Google + переход по результату выдачи + чтение сайта
            query = topics[topic_idx % len(topics)]
            topic_idx += 1
            search_url = f"https://www.google.com/search?hl={profile.hl}&gl={profile.gl}&q={query.replace(' ', '+')}"
            probe.open_url(device_id, search_url, package=browser_pkg, timeout=6.0, expected_transport_id=transport)
            if not _safe_sleep(random.uniform(3.0, 5.0), cancelled):
                return False

            for _ in range(2):
                if cancelled():
                    return False
                sx = random.randint(int(screen_w * 0.4), int(screen_w * 0.65))
                sy = random.randint(int(screen_h * 0.72), int(screen_h * 0.85))
                ey = random.randint(int(screen_h * 0.28), int(screen_h * 0.42))
                probe.input_swipe(
                    device_id, sx, sy, sx + random.randint(-25, 25), ey,
                    duration_ms=random.randint(300, 550), timeout=4.0, expected_transport_id=transport,
                )
                if not _safe_sleep(random.uniform(2.5, 4.5), cancelled):
                    return False

            # Тап по результату поиска в центральной области и чтение открытой страницы
            link_x = random.randint(int(screen_w * 0.25), int(screen_w * 0.68))
            link_y = random.randint(int(screen_h * 0.35), int(screen_h * 0.62))
            probe.input_tap(device_id, link_x, link_y, timeout=4.0, expected_transport_id=transport)
            if not _safe_sleep(random.uniform(4.0, 7.0), cancelled):
                return False
            probe.input_swipe(
                device_id,
                screen_w // 2, int(screen_h * 0.75), screen_w // 2, int(screen_h * 0.32),
                duration_ms=420, timeout=4.0, expected_transport_id=transport,
            )
            if not _safe_sleep(random.uniform(3.0, 6.0), cancelled):
                return False
            probe.input_key(device_id, 4, timeout=4.0, expected_transport_id=transport)
            if not _safe_sleep(1.5, cancelled):
                return False

            # Фаза Б: Google News (начиная со 2-го дня)
            if rule.visit_news and time.monotonic() < session_deadline:
                news_url = f"https://news.google.com/?hl={profile.locale}&gl={profile.code}&ceid={profile.ceid}"
                probe.open_url(device_id, news_url, package=browser_pkg, timeout=6.0, expected_transport_id=transport)
                if not _safe_sleep(random.uniform(4.0, 6.5), cancelled):
                    return False
                probe.input_swipe(
                    device_id,
                    screen_w // 2, int(screen_h * 0.75), screen_w // 2, int(screen_h * 0.30),
                    duration_ms=450, timeout=4.0, expected_transport_id=transport,
                )
                if not _safe_sleep(random.uniform(3.0, 5.0), cancelled):
                    return False

            # Фаза В: YouTube (начиная с 4-го дня)
            if rule.visit_youtube and time.monotonic() < session_deadline:
                has_yt = probe.package_installed(
                    device_id, package="com.google.android.youtube", timeout=5.0, expected_transport_id=transport,
                )
                if has_yt:
                    probe.launch_app(device_id, "com.google.android.youtube", timeout=6.0, expected_transport_id=transport)
                else:
                    yt_url = f"https://www.youtube.com/?gl={profile.code}&hl={profile.hl}"
                    probe.open_url(device_id, yt_url, package=browser_pkg, timeout=6.0, expected_transport_id=transport)
                if not _safe_sleep(random.uniform(5.0, 8.0), cancelled):
                    return False
                probe.input_swipe(
                    device_id,
                    screen_w // 2, int(screen_h * 0.75), screen_w // 2, int(screen_h * 0.32),
                    duration_ms=400, timeout=4.0, expected_transport_id=transport,
                )
                if not _safe_sleep(random.uniform(4.0, 7.0), cancelled):
                    return False

            # Фаза Г: Google Maps (начиная с 4-го дня)
            if rule.visit_maps and time.monotonic() < session_deadline:
                maps_url = f"https://www.google.com/maps/search/{profile.maps_query}/?hl={profile.hl}"
                probe.open_url(device_id, maps_url, package=browser_pkg, timeout=6.0, expected_transport_id=transport)
                if not _safe_sleep(random.uniform(4.0, 6.5), cancelled):
                    return False

            if time.monotonic() >= session_deadline:
                break

        plans.record_session(
            account_entry_id,
            device_id=device_id,
            region=profile.code,
            target_days=days_goal,
            day=current_day,
            phase=rule.phase,
            already_completed=already_completed,
        )
        tg.send(
            f"✅ [{device_id}] День {current_day}/{days_goal} прогрева Google ({profile.code}) завершён!"
        )
        return True

    warmup_ok = evaluate(STEP_WARMUP, perform_heavy_day_warmup)
    if cancelled():
        result["status"] = "cancelled"
    elif warmup_ok:
        result["status"] = "succeeded"
    return result
