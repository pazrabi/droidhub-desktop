"""Специализированный многодневный прогрев Google-аккаунтов с 2FA, контролем IP, аккаунта и обстановки."""

from __future__ import annotations

from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from datetime import date, datetime, timedelta, timezone
import json
import logging
from pathlib import Path
import random
import re
import sqlite3
from tempfile import NamedTemporaryFile
import time
from time import monotonic
from typing import TYPE_CHECKING, Callable
from urllib.parse import quote_plus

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
AUTH_CHALLENGE_REQUIRED = "AUTH_CHALLENGE_REQUIRED"
AGE_VERIFICATION_REQUIRED = "AGE_VERIFICATION_REQUIRED"
ACCOUNT_MISMATCH = "ACCOUNT_MISMATCH"
WARMUP_PLAN_PAUSED = "WARMUP_PLAN_PAUSED"

_LOG = logging.getLogger(__name__)

_LOADING_KEYWORDS = (
    "checking info",
    "проверка",
    "one moment",
    "подождите",
    "just a sec",
    "секунду",
)

_LOCK_SCREEN_KEYWORDS = (
    "confirmdevicecredential",
    "confirmlock",
    "verify your pin",
    "enter your pin",
    "введите pin",
    "графический ключ",
)

_CHALLENGE_KEYWORDS = (
    "verify it's you",
    "подтвердите, что это вы",
    "подтвердите свою личность",
    "докажите, что вы не робот",
    "confirm you're not a robot",
    "prove you're not a robot",
    "show you're not a robot",
    "i'm not a robot",
    "я не робот",
    "captcha",
    "recaptcha",
    "rc-anchor",
    "enter a phone number",
    "введите номер телефона",
    "type the text you hear or see",
    "введите текст с картинки",
)

_HUMAN_CHECKPOINT_TIMEOUT_SECONDS = 600.0

_CHROME_FRE_BUTTONS = (
    "Yes, I'm in",
    "Да",
    "Accept & continue",
    "Принять и продолжить",
    "Alle akzeptieren",
    "Akzeptieren und weiter",
    "Tout accepter",
    "Accepter et continuer",
    "Alles accepteren",
    "Accepteren en doorgaan",
    "Zaakceptuj wszystko",
    "Akceptuj i kontynuuj",
    "Приемам всички",
    "Tümünü kabul et",
    "Got it",
    "Понятно",
    "No thanks",
    "Нет, спасибо",
    "Use without an account",
    "Без аккаунта",
)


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
    "Accept all",
    "Принять все",
    "Alle akzeptieren",
    "Tout accepter",
    "Accepter tout",
    "Alles accepteren",
    "Zaakceptuj wszystko",
    "Приемам всички",
    "Tümünü kabul et",
    "I agree",
    "Принимаю",
    "Ich stimme zu",
    "Zustimmen",
    "J'accepte",
    "Ik ga akkoord",
    "Zgadzam się",
    "Akceptuję",
    "Съгласен съм",
    "Приемам",
    "Kabul ediyorum",
    "Accept",
    "Akzeptieren",
    "Accepter",
    "Accepteren",
    "Akkoord",
    "Yes, I'm in",
    "Да",
    "Continue",
    "Продолжить",
    "Weiter",
    "Continuer",
    "Doorgaan",
    "Dalej",
    "Продължи",
    "Devam et",
    "More",
    "Ещё",
    "Mehr",
    "Plus",
    "Meer",
    "Skip",
    "Пропустить",
)

_DMA_LINK_BUTTONS = (
    "Link all",
    "Keep all services linked",
    "Keep services linked",
    "Link services",
    "Связывать все",
    "Связать все сервисы",
    "Связать все",
    "Связать",
    "Alle Dienste verknüpfen",
    "Alle verknüpfen",
    "Verknüpfen",
    "Associer tous les services",
    "Tout associer",
    "Associer",
    "Alle services koppelen",
    "Alles koppelen",
    "Koppelen",
    "Połącz wszystkie usługi",
    "Połącz wszystko",
    "Свързване на всички услуги",
    "Свързване на всички",
    "Confirm",
    "Подтвердить",
    "Bestätigen",
    "Confirmer",
    "Bevestigen",
    "Potwierdź",
    "Потвърждавам",
    "Save",
    "Сохранить",
    "Speichern",
    "Enregistrer",
    "Opslaan",
    "Zapisz",
    "Запазване",
    "Next",
    "Далее",
    "Weiter",
    "Suivant",
    "Volgende",
    "Dalej",
    "Напред",
)

_EU_CONSENT_SCREEN_KEYWORDS = (
    "before you continue to google",
    "before you continue to youtube",
    "consent.google",
    "privacy & terms",
    "cookies and data",
    "прежде чем перейти к google",
    "прежде чем перейти на youtube",
    "bevor sie zu google weitergehen",
    "bevor sie zu youtube weitergehen",
    "cookies und daten",
    "avant de continuer vers google",
    "avant d'accéder à youtube",
    "voordat je doorgaat naar google",
    "voordat je doorgaat naar youtube",
    "zanim przejdziesz do google",
    "zanim przejdziesz do youtube",
    "преди да продължите към google",
    "google oturum açmadan",
)

_DMA_LINK_SCREEN_KEYWORDS = (
    "linked google services",
    "link google services",
    "choose which google services can link",
    "связанные сервисы google",
    "связать сервисы google",
    "verknüpfte google-dienste",
    "google-dienste verknüpfen",
    "services google associés",
    "associer vos services google",
    "gekoppelde google-services",
    "google-services koppelen",
    "połączone usługi google",
    "свързани услуги на google",
)

_AGE_VERIFICATION_KEYWORDS = (
    "verify your age",
    "confirm your age",
    "confirm you're an adult",
    "confirm you are an adult",
    "use a credit card or id to verify",
    "подтвердите свой возраст",
    "подтвердите возраст",
    "подтвердите, что вам исполнилось",
    "altersbestätigung",
    "alter bestätigen",
    "vérifier votre âge",
    "vérifiez votre âge",
    "confirmer votre âge",
    "leeftijd verifiëren",
    "bevestig je leeftijd",
    "zweryfikuj swój wiek",
    "потвърдете възрастта си",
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
    youtube_topics: tuple[str, ...] = ()
    maps_queries: tuple[str, ...] = ()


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
            "S&P 500 index fund comparison 2026",
            "mortgage refinance rates today US",
            "IRS tax deduction checklist homeowners",
            "auto insurance quote comparison tips",
            "Federal Reserve interest rate outlook",
            "home solar tax credit eligibility",
            "401k vs Roth IRA contribution limits 2026",
            "best business travel credit cards review",
        ),
        maps_query="pharmacy+near+New+York",
        youtube_topics=(
            "S&P 500 long term investing strategy 2026",
            "US housing market mortgage rates analysis",
            "Federal Reserve economy briefing today",
            "midsize SUV reliability comparison test",
            "small business tax planning tips US",
        ),
        maps_queries=(
            "pharmacy+near+New+York",
            "hardware+store+near+New+York",
            "bank+branch+near+New+York",
            "dentist+near+New+York",
            "supermarket+near+New+York",
        ),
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
            "лихви по ипотечни кредити България 2026",
            "инвестиции в ETF за начинаещи",
            "данъчна декларация физически лица срокове",
            "гражданска отговорност застраховка сравнение",
            "икономически новини Европа и България днес",
            "цени на имоти София анализ 2026",
        ),
        maps_query="аптека+София",
        youtube_topics=(
            "инвестиции в акции и ETF България 2026",
            "анализ пазар на имоти София",
            "финансова грамотност личен бюджет",
            "тест драйв семеен автомобил хибрид",
            "икономически обзор новини България",
        ),
        maps_queries=(
            "аптека+София",
            "строителен+магазин+София",
            "банков+клон+София",
            "зъболекар+София",
            "супермаркет+София",
        ),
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
            "ETF Sparplan Vergleich 2026 Deutschland",
            "Steuererklärung Tipps Arbeitnehmer Homeoffice",
            "Baufinanzierung Zinsen aktuell Vergleich",
            "Tagesgeld Zinsen Vergleich deutsche Banken",
            "Kfz Versicherung Vergleich Tipps",
            "Wirtschaftsnachrichten EZB Leitzins heute",
            "Mietrecht Nebenkostenabrechnung prüfen",
            "Altersvorsorge Rente ETF Strategie",
        ),
        maps_query="Apotheke+Berlin",
        youtube_topics=(
            "ETF Portfolio für Anfänger Finanzfluss",
            "EZB Zinsen Immobilienmarkt Deutschland Analyse 2026",
            "Steuererklärung einfach erklärt Arbeitnehmer",
            "ADAC Autotest Familienwagen Langzeittest",
            "Tagesschau Wirtschaft und Börse Analyse",
        ),
        maps_queries=(
            "Apotheke+Berlin",
            "Baumarkt+Berlin",
            "Sparkasse+Filiale+Berlin",
            "Zahnarzt+Berlin",
            "Supermarkt+Berlin",
        ),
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
            "hypotheekrente vergelijken Nederland 2026",
            "beleggen in ETF indexfondsen uitleg",
            "belastingaangifte aftrekposten eigen huis",
            "autoverzekering vergelijken beste voorwaarden",
            "economie nieuws Nederland ECB rente vandaag",
            "spaarrente vergelijken Nederlandse banken 2026",
            "energielabel woning verduurzamen subsidie",
        ),
        maps_query="Apotheek+Amsterdam",
        youtube_topics=(
            "beleggen in ETF voor beginners Nederland",
            "woningmarkt Nederland hypotheekrente analyse 2026",
            "belastingaangifte tips aftrekposten",
            "ANWB autotest elektrische gezinsauto",
            "economie en financieel nieuws uitleg",
        ),
        maps_queries=(
            "Apotheek+Amsterdam",
            "Bouwmarkt+Amsterdam",
            "Tandarts+Amsterdam",
            "Supermarkt+Amsterdam",
            "Tankstation+Amsterdam",
        ),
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
            "stocks and shares ISA rates UK 2026",
            "UK mortgage rates comparison today",
            "HMRC self assessment tax return deadlines",
            "car insurance renewal comparison tips UK",
            "Bank of England interest rate outlook 2026",
            "FTSE 100 economic news today",
            "workplace pension tax relief explained UK",
        ),
        maps_query="Pharmacy+London",
        youtube_topics=(
            "UK stocks and shares ISA explained 2026",
            "Bank of England interest rates housing market UK",
            "HMRC self assessment tax return tips",
            "What Car family SUV review UK",
            "Financial Times UK economy analysis",
        ),
        maps_queries=(
            "Pharmacy+London",
            "Hardware+store+London",
            "Dentist+London",
            "Supermarket+London",
            "Accountant+London",
        ),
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
            "placement financier PEA assurance vie 2026",
            "simulation credit immobilier taux France",
            "declaration impots revenus frais reels",
            "assurance auto comparatif devis France",
            "actualite economique France inflation BCE",
            "achat appartement frais de notaire calcul",
            "droit du travail conges payes reglementation",
        ),
        maps_query="Pharmacie+Paris",
        youtube_topics=(
            "investir en bourse PEA ETF France 2026",
            "marche immobilier France taux credit analyse",
            "optimiser ses impots sur le revenu France",
            "essai voiture hybride familiale auto moto",
            "journal economie finances analyse France",
        ),
        maps_queries=(
            "Pharmacie+Paris",
            "Magasin+bricolage+Paris",
            "Agence+bancaire+Paris",
            "Dentiste+Paris",
            "Supermarche+Paris",
        ),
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
            "kredyt hipoteczny oprocentowanie Polska 2026",
            "konto IKE IKZE inwestowanie ETF",
            "rozliczenie podatku PIT ulgi podatkowe",
            "ubezpieczenie samochodu OC AC porównanie",
            "wiadomości gospodarcze NBP stopy procentowe",
            "ceny mieszkań rynek pierwotny analiza",
        ),
        maps_query="Apteka+Warszawa",
        youtube_topics=(
            "inwestowanie w ETF IKE IKZE poradnik 2026",
            "rynek nieruchomości Polska kredyty analiza",
            "rozliczenie PIT podatki porady",
            "test samochodu rodzinnego motoryzacja",
            "wiadomości ekonomiczne biznes analiza",
        ),
        maps_queries=(
            "Apteka+Warszawa",
            "Sklep+budowlany+Warszawa",
            "Oddział+banku+Warszawa",
            "Stomatolog+Warszawa",
            "Supermarket+Warszawa",
        ),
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
            "mevduat faiz oranlari karsilastirma 2026",
            "yatirim fonlari ve borsa istanbul analizi",
            "kasko trafik sigortasi fiyat teklifi",
            "ekonomi haberleri merkez bankasi faiz karari",
            "konut kredisi hesaplama emlak piyasasi",
        ),
        maps_query="Eczane+Istanbul",
        youtube_topics=(
            "yatirim fonu ve portfoy yonetimi egitimi",
            "ekonomi ve piyasa analizi 2026",
            "otomobil test surusu aile araclari",
            "vergi ve finansal planlama rehberi",
        ),
        maps_queries=(
            "Eczane+Istanbul",
            "Yapi+market+Istanbul",
            "Banka+subesi+Istanbul",
            "Dis+hekimi+Istanbul",
            "Supermarket+Istanbul",
        ),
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
            "TFSA vs RRSP contribution limits Canada 2026",
            "Canadian mortgage renewal rates today",
            "CRA income tax filing deductions guide",
            "car insurance quotes comparison Ontario",
            "Bank of Canada interest rate news today",
        ),
        maps_query="Pharmacy+Toronto",
        youtube_topics=(
            "TFSA RRSP investing strategy Canada 2026",
            "Bank of Canada mortgage rates housing analysis",
            "CRA personal tax filing tips Canada",
            "SUV family vehicle winter review Canada",
        ),
        maps_queries=(
            "Pharmacy+Toronto",
            "Hardware+store+Toronto",
            "Bank+branch+Toronto",
            "Dentist+Toronto",
            "Grocery+store+Toronto",
        ),
    ),
}


@dataclass(frozen=True)
class DayWarmupRule:
    day: int
    phase: str
    search_count: int
    scroll_cycles: int
    session_minutes: int
    visit_news: bool
    visit_youtube: bool
    visit_maps: bool
    require_login_flow: bool
    visit_gmail: bool = False
    visit_play_store: bool = False


def get_day_rule(day: int, target_days: int) -> DayWarmupRule:
    """Возвращает правила активности для конкретного дня прогрева (1..target_days)."""
    clamped_day = max(1, min(day, max(1, target_days)))
    if clamped_day == 1:
        return DayWarmupRule(
            day=1,
            phase="day1_init",
            search_count=2,
            scroll_cycles=2,
            session_minutes=4,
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
            session_minutes=7,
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
            session_minutes=10,
            visit_news=True,
            visit_youtube=True,
            visit_maps=True,
            require_login_flow=False,
        )
    if clamped_day <= 14:
        return DayWarmupRule(
            day=clamped_day,
            phase="trust_building",
            search_count=6,
            scroll_cycles=6,
            session_minutes=12,
            visit_news=True,
            visit_youtube=True,
            visit_maps=True,
            require_login_flow=False,
            visit_gmail=True,
        )
    return DayWarmupRule(
        day=clamped_day,
        phase="long_term_retention",
        search_count=6,
        scroll_cycles=6,
        session_minutes=14,
        visit_news=True,
        visit_youtube=True,
        visit_maps=True,
        require_login_flow=False,
        visit_gmail=True,
        visit_play_store=True,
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
            if plan.get("status") in ("completed", "cancelled"):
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
        auth_route: str = "android_settings",
        strict_env: bool = True,
        tg_notify: bool = True,
        auto_continue: bool = True,
        force_session: bool = False,
        today: str | None = None,
    ) -> tuple[int, DayWarmupRule, bool]:
        """Проверяет правила отлеги и возвращает (current_day, rule, already_completed)."""
        today_str = today or date.today().isoformat()
        with self._edit() as all_plans:
            plan = all_plans.get(account_entry_id)
            if plan is None or plan.get("status") == "cancelled":
                plan = {
                    "account_entry_id": account_entry_id,
                    "region": region,
                    "device_id": device_id,
                    "target_days": target_days,
                    "auth_route": auth_route,
                    "strict_env": strict_env,
                    "tg_notify": tg_notify,
                    "auto_continue": auto_continue,
                    "paused": False,
                    "next_session_at": "",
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

            if not force_session and plan.get("paused"):
                raise ProbeError(WARMUP_PLAN_PAUSED)

            if not force_session and plan.get("last_session_date") == today_str:
                raise ProbeError(WARMUP_DAY_COOLDOWN)

            plan["auth_route"] = auth_route
            plan["strict_env"] = strict_env
            plan["tg_notify"] = tg_notify
            all_plans[account_entry_id] = plan
            self._write_all(all_plans)
            next_day = completed + 1
            return next_day, get_day_rule(next_day, target_days), False

    @staticmethod
    def _compute_next_session_at(now_utc: datetime) -> str:
        """Планирует следующий сеанс на следующий календарный день (минимум +18ч, случайное время)."""
        local_now = now_utc.astimezone()
        tomorrow = local_now.date() + timedelta(days=1)
        hour = random.randint(10, 16)
        minute = random.randint(0, 59)
        target_local = datetime(
            tomorrow.year, tomorrow.month, tomorrow.day, hour, minute,
            tzinfo=local_now.tzinfo,
        )
        min_next = local_now + timedelta(hours=18)
        chosen = max(target_local, min_next)
        return chosen.astimezone(timezone.utc).isoformat()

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
        auth_route: str = "android_settings",
        strict_env: bool = True,
        tg_notify: bool = True,
        today: str | None = None,
    ) -> dict:
        today_str = today or date.today().isoformat()
        now_utc = datetime.now(timezone.utc)
        now_iso = now_utc.isoformat()
        with self._edit() as all_plans:
            plan = all_plans.get(account_entry_id) or {
                "account_entry_id": account_entry_id,
                "region": region,
                "device_id": device_id,
                "target_days": target_days,
                "completed_days": 0,
                "auto_continue": True,
                "paused": False,
                "history": [],
            }
            plan["region"] = region
            plan["device_id"] = device_id
            plan["target_days"] = target_days
            plan["auth_route"] = auth_route
            plan["strict_env"] = strict_env
            plan["tg_notify"] = tg_notify
            plan.setdefault("auto_continue", True)
            plan["paused"] = False
            if not already_completed:
                plan["completed_days"] = max(int(plan.get("completed_days", 0)), day)
            plan["last_session_date"] = today_str
            plan["last_session_at"] = now_iso
            done = plan["completed_days"] >= target_days
            plan["status"] = "completed" if done else "active"
            plan["next_session_at"] = "" if done else self._compute_next_session_at(now_utc)
            history = list(plan.get("history") or [])
            history.append({"day": day, "date": today_str, "phase": phase, "at": now_iso})
            plan["history"] = history[-60:]
            all_plans[account_entry_id] = plan
            self._write_all(all_plans)
            return dict(plan)

    def set_paused(self, account_entry_id: str, paused: bool) -> dict | None:
        with self._edit() as all_plans:
            plan = all_plans.get(account_entry_id)
            if plan is None or plan.get("status") in ("completed", "cancelled"):
                return None
            plan["paused"] = bool(paused)
            if not paused and plan.get("status") == "paused":
                plan["status"] = "active"
            all_plans[account_entry_id] = plan
            self._write_all(all_plans)
            return dict(plan)

    def cancel_plan(self, account_entry_id: str) -> dict | None:
        with self._edit() as all_plans:
            plan = all_plans.get(account_entry_id)
            if plan is None:
                return None
            plan["status"] = "cancelled"
            plan["auto_continue"] = False
            plan["paused"] = False
            plan["next_session_at"] = ""
            all_plans[account_entry_id] = plan
            self._write_all(all_plans)
            return dict(plan)

    def due_plans(self, *, now: datetime | None = None, today: str | None = None) -> list[dict]:
        """Возвращает планы с автопродолжением, у которых наступило время следующего дня."""
        current_utc = now if now is not None else datetime.now(timezone.utc)
        if current_utc.tzinfo is None:
            current_utc = current_utc.replace(tzinfo=timezone.utc)
        today_str = today or current_utc.astimezone().date().isoformat()
        due: list[dict] = []
        for plan in self.unfinished():
            if plan.get("paused") or plan.get("auto_continue") is False:
                continue
            if plan.get("last_session_date") == today_str:
                continue
            next_at_raw = plan.get("next_session_at") or ""
            if next_at_raw:
                try:
                    next_at = datetime.fromisoformat(next_at_raw)
                    if next_at.tzinfo is None:
                        next_at = next_at.replace(tzinfo=timezone.utc)
                    if current_utc < next_at:
                        continue
                except ValueError:
                    pass
            due.append(plan)
        return due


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
            timeout=8.0,
            expected_transport_id=transport,
        )
        raw = probe.shell(
            device_id,
            ["cat", "/data/local/tmp/window_dump.xml"],
            timeout=5.0,
            expected_transport_id=transport,
        )
        return raw if isinstance(raw, str) else ""
    except Exception:
        return ""


def _wait_and_dump_ui(
    probe: USBReadinessProbe,
    device_id: str,
    transport: str,
    *,
    cancelled: Callable[[], bool],
    timeout: float = 20.0,
    screen_h: int = 1600,
) -> str:
    """Ждёт завершения экранов загрузки Google ('Проверка...' / пустой WebView) и возвращает UI-дамп."""
    deadline = monotonic() + timeout
    interactive_kws = (
        *_2FA_KEYWORDS,
        *_PASSWORD_KEYWORDS,
        *_CHALLENGE_KEYWORDS,
        *_LOCK_SCREEN_KEYWORDS,
        *_CONSENT_BUTTONS,
        "use another account",
        "добавить аккаунт",
        "сменить аккаунт",
        "choose an account",
        "выберите аккаунт",
        "forgot email",
        "забыли адрес",
    )
    while True:
        xml_text = _dump_ui(probe, device_id, transport)
        lowered = xml_text.lower()
        is_loading = any(kw in lowered for kw in _LOADING_KEYWORDS)
        has_input_or_button = (
            bool(_extract_content_edit_texts(xml_text, screen_h=screen_h))
            or _find_action_button(xml_text, ("Далее", "Next", "Войти", "Sign in")) is not None
        )
        has_known_prompt = any(kw in lowered for kw in interactive_kws)
        blank_webview = ("webview" in lowered or "progressbar" in lowered) and not has_input_or_button and not has_known_prompt
        if xml_text and (not is_loading and not blank_webview or has_input_or_button):
            return xml_text
        if monotonic() >= deadline or not _safe_sleep(1.2, cancelled):
            return xml_text


def _get_current_focus(probe: USBReadinessProbe, device_id: str, transport: str) -> str:
    """Возвращает строку mCurrentFocus из dumpsys window displays (пустую при отсутствии/моке)."""
    try:
        out = probe.shell(
            device_id, ["dumpsys", "window", "displays"], timeout=4.0, expected_transport_id=transport,
        )
        if not isinstance(out, str):
            return ""
        for line in out.splitlines():
            if "mCurrentFocus=" in line or "mFocusedApp=" in line:
                return line.strip()
        return ""
    except Exception:
        return ""


def _is_auth_foreground(probe: USBReadinessProbe, device_id: str, transport: str, auth_route: str) -> bool:
    """Проверяет, что фокус не ушёл в лаунчер или глобальный поиск перед вводом логина/пароля."""
    focus = _get_current_focus(probe, device_id, transport).lower()
    if not focus:
        return True
    if any(bad in focus for bad in ("searchlite", "quicksearchbox", "launcher")):
        return False
    if auth_route == "android_settings":
        return any(ok in focus for ok in ("com.google.android.gms", "com.android.settings", "webview"))
    return any(ok in focus for ok in ("chrome", "browser", "com.google.android.gms", "webview"))


def _is_keyboard_active(probe: USBReadinessProbe, device_id: str, transport: str) -> bool:
    """Проверяет по `dumpsys input_method`, открыта ли экранная клавиатура."""
    try:
        out = probe.shell(
            device_id, ["dumpsys", "input_method"], timeout=4.0, expected_transport_id=transport,
        )
        if not isinstance(out, str):
            return False
        return "mInputShown=true" in out or "mServedInputConnectionWrapper" in out and "isActive=true" in out
    except Exception:
        return False


def _tap_input_field(
    probe: USBReadinessProbe,
    device_id: str,
    transport: str,
    xml_text: str,
    screen_w: int,
    screen_h: int,
    *,
    default_y_ratio: float,
    cancelled: Callable[[], bool],
) -> None:
    """Находит и фокусирует поле ввода (через XML-дамп или пробы WebView с проверкой клавиатуры)."""
    fields = _extract_content_edit_texts(xml_text, screen_h=screen_h)
    if fields:
        probe.input_tap(device_id, fields[0][0], fields[0][1], timeout=6.0, expected_transport_id=transport)
        return

    if "com.google.android.gms" in xml_text or "WebView" in xml_text:
        for ratio in (default_y_ratio, min(0.50, default_y_ratio + 0.06), max(0.38, default_y_ratio + 0.12)):
            if cancelled():
                return
            probe.input_tap(
                device_id, screen_w // 2, int(screen_h * ratio),
                timeout=6.0, expected_transport_id=transport,
            )
            if not _safe_sleep(0.4, cancelled):
                return
            if _is_keyboard_active(probe, device_id, transport):
                return
        return

    probe.input_key(device_id, 61, timeout=6.0, expected_transport_id=transport)


def _open_google_auth_entry(
    probe: USBReadinessProbe,
    device_id: str,
    transport: str,
    *,
    auth_route: str,
) -> None:
    """Открывает экран входа в Google-аккаунт (Настройки Android или Chrome AddSession)."""
    if auth_route == "android_settings":
        probe.shell(
            device_id,
            ["am", "start", "-W", "-a", "android.settings.ADD_ACCOUNT_SETTINGS", "--esa", "account_types", "com.google"],
            timeout=8.0,
            expected_transport_id=transport,
        )
        return
    has_chrome = probe.package_installed(
        device_id, package="com.android.chrome", timeout=5.0, expected_transport_id=transport,
    )
    pkg = "com.android.chrome" if has_chrome else None
    probe.open_url(
        device_id, "https://accounts.google.com/AddSession", package=pkg, timeout=8.0, expected_transport_id=transport,
    )


def _input_text_timeout(text: str) -> float:
    return max(12.0, 5.0 + len(text) * 0.45)


def _handle_chrome_first_run(
    probe: USBReadinessProbe,
    device_id: str,
    transport: str,
    cancelled: Callable[[], bool],
) -> None:
    """Закрывает экраны приветствия Chrome (FRE), если браузер запускается впервые."""
    for _ in range(3):
        if cancelled():
            return
        xml_fre = _dump_ui(probe, device_id, transport)
        btn = _find_action_button(xml_fre, _CHROME_FRE_BUTTONS)
        if not btn:
            return
        probe.input_tap(device_id, btn[0], btn[1], timeout=8.0, expected_transport_id=transport)
        if not _safe_sleep(1.5, cancelled):
            return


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


def warmup_checkpoint_path(device_id: str, *, base_dir: Path | None = None) -> Path:
    """Путь к файлу паузы ручного подтверждения (капча / 2FA / PIN) для устройства."""
    safe = re.sub(r"[^A-Za-z0-9_.-]+", "_", (device_id or "device").strip()) or "device"
    root = Path(base_dir) if base_dir is not None else get_default_storage_dir()
    return root / f"warmup_pause_{safe}.json"


def _write_checkpoint_json(path: Path, payload: dict) -> None:
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with NamedTemporaryFile(mode="w", dir=path.parent, encoding="utf-8", delete=False) as tmp:
        temp_path = Path(tmp.name)
        try:
            json.dump(payload, tmp, ensure_ascii=False)
            tmp.flush()
            temp_path.replace(path)
        finally:
            temp_path.unlink(missing_ok=True)


def write_warmup_checkpoint(
    device_id: str,
    *,
    account_login: str,
    reason: str,
    code: str,
    message: str,
    base_dir: Path | None = None,
) -> None:
    path = warmup_checkpoint_path(device_id, base_dir=base_dir)
    _write_checkpoint_json(
        path,
        {
            "device_id": device_id,
            "account_login": account_login,
            "reason": reason,
            "code": code,
            "message": message,
            "resumed": False,
            "created_at": datetime.now(timezone.utc).isoformat(),
        },
    )


def get_warmup_checkpoint(device_id: str, *, base_dir: Path | None = None) -> dict | None:
    path = warmup_checkpoint_path(device_id, base_dir=base_dir)
    try:
        raw = path.read_text(encoding="utf-8")
        data = json.loads(raw)
        if isinstance(data, dict):
            return data
    except (OSError, ValueError):
        return None
    return None


def mark_warmup_checkpoint_resumed(device_id: str, *, base_dir: Path | None = None) -> bool:
    path = warmup_checkpoint_path(device_id, base_dir=base_dir)
    data = get_warmup_checkpoint(device_id, base_dir=base_dir)
    if data is None:
        return False
    data["resumed"] = True
    try:
        _write_checkpoint_json(path, data)
    except OSError:
        return False
    return True


def _consume_warmup_checkpoint_resumed(device_id: str, *, base_dir: Path | None = None) -> bool:
    path = warmup_checkpoint_path(device_id, base_dir=base_dir)
    data = get_warmup_checkpoint(device_id, base_dir=base_dir)
    if not data or not data.get("resumed"):
        return False
    data["resumed"] = False
    try:
        _write_checkpoint_json(path, data)
    except OSError:
        pass
    return True


def clear_warmup_checkpoint(device_id: str, *, base_dir: Path | None = None) -> None:
    try:
        warmup_checkpoint_path(device_id, base_dir=base_dir).unlink(missing_ok=True)
    except OSError:
        pass


def _is_challenge_screen(xml_text: str) -> bool:
    lowered = (xml_text or "").lower()
    return any(kw in lowered for kw in _CHALLENGE_KEYWORDS)


def _is_age_verification_screen(xml_text: str) -> bool:
    lowered = (xml_text or "").lower()
    return any(kw in lowered for kw in _AGE_VERIFICATION_KEYWORDS)


def _dismiss_eu_consent_or_dma(
    probe: USBReadinessProbe,
    device_id: str,
    transport: str,
    *,
    cancelled: Callable[[], bool],
    max_steps: int = 3,
) -> bool:
    """Закрывает GDPR/cookie-баннеры ЕС и подтверждает связку сервисов Google по DMA."""
    tapped_any = False
    for _ in range(max_steps):
        if cancelled():
            return tapped_any
        xml_cur = _dump_ui(probe, device_id, transport)
        if not xml_cur.strip():
            break
        lowered = xml_cur.lower()
        btn = None
        if any(kw in lowered for kw in _DMA_LINK_SCREEN_KEYWORDS):
            btn = _find_action_button(xml_cur, _DMA_LINK_BUTTONS)
        elif any(kw in lowered for kw in _EU_CONSENT_SCREEN_KEYWORDS):
            btn = _find_action_button(xml_cur, _CONSENT_BUTTONS)
        if not btn:
            break
        probe.input_tap(device_id, btn[0], btn[1], timeout=6.0, expected_transport_id=transport)
        tapped_any = True
        if not _safe_sleep(1.5, cancelled):
            return tapped_any
    return tapped_any


def _wait_for_human_checkpoint(
    probe: USBReadinessProbe,
    device_id: str,
    transport: str,
    *,
    account_login: str,
    reason: str,
    code: str,
    human_message: str,
    auth_route: str,
    notifier: TelegramNotifier,
    cancelled: Callable[[], bool],
    is_still_checkpoint: Callable[[str], bool],
    screen_h: int = 1600,
    checkpoint_dir: Path | None = None,
    timeout: float | None = None,
) -> tuple[str, str]:
    """Приостанавливает вход на месте до завершения ручного действия (капча/PIN/2FA) и продолжает дальше."""
    wait_seconds = _HUMAN_CHECKPOINT_TIMEOUT_SECONDS if timeout is None else max(0.0, float(timeout))
    notifier.send(f"⏸ [{device_id}] {human_message}")
    write_warmup_checkpoint(
        device_id,
        account_login=account_login,
        reason=reason,
        code=code,
        message=human_message,
        base_dir=checkpoint_dir,
    )
    deadline = monotonic() + wait_seconds
    try:
        while True:
            if cancelled():
                return "cancelled", ""
            if monotonic() >= deadline:
                raise ProbeError(code)
            for _ in range(5):
                if cancelled() or monotonic() >= deadline:
                    break
                if _consume_warmup_checkpoint_resumed(device_id, base_dir=checkpoint_dir):
                    break
                if not _safe_sleep(0.5, cancelled):
                    return "cancelled", ""
            if cancelled():
                return "cancelled", ""
            if reason in {"lock_screen", "challenge", "2fa"} and auth_route == "android_settings" and _has_google_account(
                _get_google_accounts(probe, device_id, transport), account_login,
            ):
                return "signed_in", ""
            xml_now = _wait_and_dump_ui(
                probe, device_id, transport, cancelled=cancelled, timeout=10.0, screen_h=screen_h,
            )
            if cancelled():
                return "cancelled", ""
            if xml_now and not is_still_checkpoint(xml_now):
                return "resumed", xml_now
            if monotonic() >= deadline:
                raise ProbeError(code)
    finally:
        clear_warmup_checkpoint(device_id, base_dir=checkpoint_dir)


def _ensure_browser_google_account(
    probe: USBReadinessProbe,
    device_id: str,
    transport: str,
    account: AccountCredentials,
    *,
    totp_secret: str | None,
    notifier: TelegramNotifier,
    cancelled: Callable[[], bool],
    screen_w: int,
    screen_h: int,
    checkpoint_dir: Path | None = None,
) -> bool:
    """Проверяет активный аккаунт в Chrome и переключает его на целевой через AccountChooser."""
    if not account.login:
        return True
    has_chrome = probe.package_installed(
        device_id, package="com.android.chrome", timeout=5.0, expected_transport_id=transport,
    )
    pkg = "com.android.chrome" if has_chrome else None
    probe.open_url(
        device_id, "https://myaccount.google.com/", package=pkg, timeout=8.0, expected_transport_id=transport,
    )
    if not _safe_sleep(2.5, cancelled):
        return False
    _handle_chrome_first_run(probe, device_id, transport, cancelled)
    xml_browser = _wait_and_dump_ui(
        probe, device_id, transport, cancelled=cancelled, timeout=12.0, screen_h=screen_h,
    )
    if not xml_browser.strip():
        return True

    lowered = xml_browser.lower()
    target_present = account.login.lower() in lowered
    wrong_emails = detect_other_google_emails(xml_browser, account.login)
    sign_in_btn = _find_action_button(xml_browser, ("Войти", "Sign in", "Добавить аккаунт", "Use another account"))

    # Если Chrome показывает промо "Продолжить как <Target>" / включение синхронизации — подтверждаем в 1 тап
    if target_present and not wrong_emails:
        sync_hint = any(k in lowered for k in ("синхрониз", "sync", "продолжить как", "continue as"))
        if sync_hint:
            confirm_btn = _find_action_button(
                xml_browser, ("Продолжить", "Continue", "Да", "Yes, I'm in", "Включить", account.login),
            )
            if confirm_btn:
                probe.input_tap(device_id, confirm_btn[0], confirm_btn[1], timeout=6.0, expected_transport_id=transport)
                if not _safe_sleep(2.5, cancelled):
                    return False
        if not sign_in_btn:
            return True

    # Открываем AccountChooser — если аккаунт уже есть в Android GMS, достаточно выбрать его из списка
    chooser_url = "https://accounts.google.com/AccountChooser?continue=https://myaccount.google.com/"
    probe.open_url(device_id, chooser_url, package=pkg, timeout=8.0, expected_transport_id=transport)
    if not _safe_sleep(3.0, cancelled):
        return False
    xml_chooser = _wait_and_dump_ui(
        probe, device_id, transport, cancelled=cancelled, timeout=15.0, screen_h=screen_h,
    )
    pick_btn = _find_action_button(xml_chooser, (account.login,))
    if pick_btn:
        probe.input_tap(device_id, pick_btn[0], pick_btn[1], timeout=6.0, expected_transport_id=transport)
        if not _safe_sleep(3.0, cancelled):
            return False
        xml_after = _wait_and_dump_ui(
            probe, device_id, transport, cancelled=cancelled, timeout=15.0, screen_h=screen_h,
        )
        lowered_after = xml_after.lower()
        if _is_challenge_screen(xml_after):
            status_cp, xml_resumed = _wait_for_human_checkpoint(
                probe, device_id, transport,
                account_login=account.login,
                reason="browser_account",
                code=AUTH_CHALLENGE_REQUIRED,
                human_message=(
                    f"При переключении Chrome на {account.login} появилась проверка/капча. "
                    "Пройдите её на телефоне — скрипт продолжит автоматически."
                ),
                auth_route="browser",
                notifier=notifier,
                cancelled=cancelled,
                is_still_checkpoint=_is_challenge_screen,
                screen_h=screen_h,
                checkpoint_dir=checkpoint_dir,
            )
            if status_cp == "cancelled":
                return False
            xml_after = xml_resumed
            lowered_after = xml_after.lower()
        if account.password and (
            any(k in lowered_after for k in _PASSWORD_KEYWORDS)
            or (bool(_extract_content_edit_texts(xml_after, screen_h=screen_h)) and not any(k in lowered_after for k in _2FA_KEYWORDS))
        ):
            _tap_input_field(
                probe, device_id, transport, xml_after, screen_w, screen_h,
                default_y_ratio=0.42, cancelled=cancelled,
            )
            if not _safe_sleep(0.5, cancelled):
                return False
            probe.input_text(
                device_id, account.password, timeout=_input_text_timeout(account.password), expected_transport_id=transport,
            )
            if not _safe_sleep(0.5, cancelled):
                return False
            next_btn = _find_action_button(xml_after, ("Далее", "Next", "Войти", "Sign in", "Продолжить"))
            if next_btn:
                if next_btn[1] >= int(screen_h * 0.65) and _is_keyboard_active(probe, device_id, transport):
                    probe.input_key(device_id, 4, timeout=6.0, expected_transport_id=transport)
                    if not _safe_sleep(0.4, cancelled):
                        return False
                probe.input_tap(device_id, next_btn[0], next_btn[1], timeout=6.0, expected_transport_id=transport)
            else:
                probe.input_key(device_id, 66, timeout=6.0, expected_transport_id=transport)
            if not _safe_sleep(3.5, cancelled):
                return False
            xml_after = _wait_and_dump_ui(
                probe, device_id, transport, cancelled=cancelled, timeout=12.0, screen_h=screen_h,
            )
            lowered_after = xml_after.lower()
        if any(k in lowered_after for k in _2FA_KEYWORDS) and totp_secret:
            code = generate_totp_code(totp_secret)
            _tap_input_field(
                probe, device_id, transport, xml_after, screen_w, screen_h,
                default_y_ratio=0.42, cancelled=cancelled,
            )
            if not _safe_sleep(0.5, cancelled):
                return False
            probe.input_text(device_id, code, timeout=10.0, expected_transport_id=transport)
            if not _safe_sleep(0.5, cancelled):
                return False
            btn_2fa = _find_action_button(xml_after, ("Далее", "Next", "Подтвердить", "Verify"))
            if btn_2fa:
                probe.input_tap(device_id, btn_2fa[0], btn_2fa[1], timeout=6.0, expected_transport_id=transport)
            else:
                probe.input_key(device_id, 66, timeout=6.0, expected_transport_id=transport)
            if not _safe_sleep(3.5, cancelled):
                return False
        confirm_after = _find_action_button(xml_after, (*_DMA_LINK_BUTTONS, *_CONSENT_BUTTONS))
        if confirm_after:
            probe.input_tap(device_id, confirm_after[0], confirm_after[1], timeout=6.0, expected_transport_id=transport)
            if not _safe_sleep(2.5, cancelled):
                return False

    probe.open_url(device_id, "https://myaccount.google.com/", package=pkg, timeout=8.0, expected_transport_id=transport)
    if not _safe_sleep(2.5, cancelled):
        return False
    _dismiss_eu_consent_or_dma(probe, device_id, transport, cancelled=cancelled)
    xml_verify = _wait_and_dump_ui(
        probe, device_id, transport, cancelled=cancelled, timeout=12.0, screen_h=screen_h,
    )
    if not xml_verify.strip():
        return True
    wrong_after = detect_other_google_emails(xml_verify, account.login)
    signed_out = (
        account.login.lower() not in xml_verify.lower()
        and _find_action_button(xml_verify, ("Войти", "Sign in")) is not None
    )
    if (wrong_after and account.login.lower() not in xml_verify.lower()) or signed_out:
        status_br, _ = _wait_for_human_checkpoint(
            probe, device_id, transport,
            account_login=account.login,
            reason="browser_account",
            code=ACCOUNT_MISMATCH,
            human_message=(
                f"В Chrome активен другой аккаунт ({', '.join(wrong_after) or 'не выполнен вход'}) "
                f"вместо {account.login}. Выберите {account.login} в браузере — скрипт продолжит автоматически."
            ),
            auth_route="browser",
            notifier=notifier,
            cancelled=cancelled,
            is_still_checkpoint=lambda x: bool(
                (detect_other_google_emails(x, account.login) and account.login.lower() not in x.lower())
                or (account.login.lower() not in x.lower() and _find_action_button(x, ("Войти", "Sign in")) is not None)
            ),
            screen_h=screen_h,
            checkpoint_dir=checkpoint_dir,
        )
        if status_br == "cancelled":
            return False
    return True


def _select_target_account_in_app(
    probe: USBReadinessProbe,
    device_id: str,
    transport: str,
    account_login: str,
    *,
    cancelled: Callable[[], bool],
) -> None:
    """Если приложение (YouTube/Gmail/Play Store) показало выбор аккаунта — выбирает целевой."""
    if not account_login or cancelled():
        return
    xml_app = _dump_ui(probe, device_id, transport)
    if not xml_app.strip():
        return
    btn = _find_action_button(
        xml_app,
        (
            account_login,
            "Продолжить",
            "Continue",
            "Weiter",
            "Continuer",
            "Doorgaan",
            "Dalej",
            "Продължи",
            "Devam et",
            "Готово",
            "Got it",
        ),
    )
    if btn:
        probe.input_tap(device_id, btn[0], btn[1], timeout=6.0, expected_transport_id=transport)
        _safe_sleep(1.5, cancelled)
    _dismiss_eu_consent_or_dma(probe, device_id, transport, cancelled=cancelled, max_steps=2)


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
    checkpoint_dir: Path | None = None,
) -> bool:
    """Выполняет вход в Google-аккаунт с ожиданием прогрузки, 2FA TOTP и проверкой браузера."""
    if not account.login:
        return True

    screen_w, screen_h = _get_screen_dimensions(probe, device_id, transport)
    existing_accounts = _get_google_accounts(probe, device_id, transport)
    if _has_google_account(existing_accounts, account.login):
        return _ensure_browser_google_account(
            probe, device_id, transport, account,
            totp_secret=totp_secret, notifier=notifier, cancelled=cancelled,
            screen_w=screen_w, screen_h=screen_h, checkpoint_dir=checkpoint_dir,
        )

    if existing_accounts:
        notifier.send(
            f"⚠️ [{device_id}] На телефоне уже есть другие Google-аккаунты: "
            f"{', '.join(existing_accounts)}. Добавляю целевой {account.login}."
        )

    _open_google_auth_entry(probe, device_id, transport, auth_route=auth_route)

    if not _safe_sleep(3.5, cancelled):
        return False

    if auth_route != "android_settings":
        _handle_chrome_first_run(probe, device_id, transport, cancelled)

    # Ждём прогрузки экрана входа (пропускаем спиннер "Проверка..." / пустой WebView / PIN-блокировку)
    xml_email = _wait_and_dump_ui(
        probe, device_id, transport, cancelled=cancelled, timeout=20.0, screen_h=screen_h,
    )
    if any(kw in xml_email.lower() for kw in _LOCK_SCREEN_KEYWORDS):
        status_pin, xml_after_pin = _wait_for_human_checkpoint(
            probe, device_id, transport,
            account_login=account.login,
            reason="lock_screen",
            code=AUTH_NOT_CONFIRMED,
            human_message=(
                f"Телефон запросил PIN/разблокировку для добавления {account.login}. "
                "Разблокируйте телефон — сценарий автоматически продолжит вход."
            ),
            auth_route=auth_route,
            notifier=notifier,
            cancelled=cancelled,
            is_still_checkpoint=lambda x: any(kw in x.lower() for kw in _LOCK_SCREEN_KEYWORDS),
            screen_h=screen_h,
            checkpoint_dir=checkpoint_dir,
            timeout=min(120.0, _HUMAN_CHECKPOINT_TIMEOUT_SECONDS),
        )
        if status_pin == "cancelled":
            return False
        if status_pin == "signed_in":
            return True
        xml_email = xml_after_pin

    # Если Chrome/Google показал выбор аккаунта — выбираем "Добавить аккаунт" / целевой аккаунт
    use_another = _find_action_button(
        xml_email, ("Use another account", "Добавить аккаунт", "Сменить аккаунт", account.login),
    )
    if use_another and not _extract_content_edit_texts(xml_email, screen_h=screen_h):
        probe.input_tap(device_id, use_another[0], use_another[1], timeout=6.0, expected_transport_id=transport)
        if not _safe_sleep(2.5, cancelled):
            return False
        xml_email = _wait_and_dump_ui(
            probe, device_id, transport, cancelled=cancelled, timeout=15.0, screen_h=screen_h,
        )

    if not _is_auth_foreground(probe, device_id, transport, auth_route):
        _open_google_auth_entry(probe, device_id, transport, auth_route=auth_route)
        if not _safe_sleep(3.5, cancelled):
            return False
        xml_email = _wait_and_dump_ui(
            probe, device_id, transport, cancelled=cancelled, timeout=15.0, screen_h=screen_h,
        )
        if not _is_auth_foreground(probe, device_id, transport, auth_route):
            raise ProbeError(AUTH_NOT_CONFIRMED)

    # --- Этап 1: Ввод Email ---
    _tap_input_field(
        probe, device_id, transport, xml_email, screen_w, screen_h,
        default_y_ratio=0.42, cancelled=cancelled,
    )
    if not _safe_sleep(0.6, cancelled):
        return False
    probe.input_text(
        device_id, account.login, timeout=_input_text_timeout(account.login), expected_transport_id=transport,
    )
    if not _safe_sleep(0.6, cancelled):
        return False

    next_btn = _find_action_button(xml_email, ("Далее", "Next", "Продолжить", "Continue"))
    if next_btn:
        if next_btn[1] >= int(screen_h * 0.65) and _is_keyboard_active(probe, device_id, transport):
            probe.input_key(device_id, 4, timeout=6.0, expected_transport_id=transport)
            if not _safe_sleep(0.4, cancelled):
                return False
        probe.input_tap(device_id, next_btn[0], next_btn[1], timeout=6.0, expected_transport_id=transport)
    else:
        probe.input_key(device_id, 66, timeout=6.0, expected_transport_id=transport)

    if not _safe_sleep(3.5, cancelled):
        return False

    # --- Этап 2: Ввод пароля (с паузой при капче и продолжением со следующего экрана) ---
    xml_pending = ""
    if account.password:
        xml_pass = _wait_and_dump_ui(
            probe, device_id, transport, cancelled=cancelled, timeout=18.0, screen_h=screen_h,
        )
        if _is_challenge_screen(xml_pass):
            status_cp, xml_resumed = _wait_for_human_checkpoint(
                probe, device_id, transport,
                account_login=account.login,
                reason="challenge",
                code=AUTH_CHALLENGE_REQUIRED,
                human_message=(
                    f"Появилась капча/проверка для {account.login}. "
                    "Пройдите её на телефоне и нажмите «Далее» — вход продолжится с этого места."
                ),
                auth_route=auth_route,
                notifier=notifier,
                cancelled=cancelled,
                is_still_checkpoint=_is_challenge_screen,
                screen_h=screen_h,
                checkpoint_dir=checkpoint_dir,
            )
            if status_cp == "cancelled":
                return False
            if status_cp == "signed_in":
                return True
            xml_pass = xml_resumed

        lowered_pass = xml_pass.lower()
        has_password_prompt = (
            any(kw in lowered_pass for kw in _PASSWORD_KEYWORDS)
            or (
                bool(_extract_content_edit_texts(xml_pass, screen_h=screen_h))
                and not any(kw in lowered_pass for kw in _2FA_KEYWORDS)
            )
        )
        if has_password_prompt:
            if not _is_auth_foreground(probe, device_id, transport, auth_route):
                notifier.send(f"⚠️ [{device_id}] Фокус ушёл с экрана входа Google до ввода пароля {account.login}.")
                raise ProbeError(AUTH_NOT_CONFIRMED)

            _tap_input_field(
                probe, device_id, transport, xml_pass, screen_w, screen_h,
                default_y_ratio=0.42, cancelled=cancelled,
            )
            if not _safe_sleep(0.6, cancelled):
                return False
            probe.input_text(
                device_id, account.password, timeout=_input_text_timeout(account.password), expected_transport_id=transport,
            )
            if not _safe_sleep(0.6, cancelled):
                return False

            pass_btn = _find_action_button(xml_pass, ("Далее", "Next", "Войти", "Sign in", "Продолжить"))
            if pass_btn:
                if pass_btn[1] >= int(screen_h * 0.65) and _is_keyboard_active(probe, device_id, transport):
                    probe.input_key(device_id, 4, timeout=6.0, expected_transport_id=transport)
                    if not _safe_sleep(0.4, cancelled):
                        return False
                probe.input_tap(device_id, pass_btn[0], pass_btn[1], timeout=6.0, expected_transport_id=transport)
            else:
                probe.input_key(device_id, 66, timeout=6.0, expected_transport_id=transport)

            if not _safe_sleep(4.0, cancelled):
                return False
        else:
            xml_pending = xml_pass

    # --- Этап 3–4: 2FA (TOTP или пауза), доп. капча/проверки и соглашения Google ---
    for step_idx in range(4):
        if cancelled():
            return False
        xml_cur = xml_pending if (step_idx == 0 and xml_pending) else _wait_and_dump_ui(
            probe, device_id, transport, cancelled=cancelled, timeout=15.0, screen_h=screen_h,
        )
        xml_pending = ""
        if any(kw in xml_cur.lower() for kw in _2FA_KEYWORDS):
            if totp_secret:
                code = generate_totp_code(totp_secret)
                _tap_input_field(
                    probe, device_id, transport, xml_cur, screen_w, screen_h,
                    default_y_ratio=0.42, cancelled=cancelled,
                )
                if not _safe_sleep(0.5, cancelled):
                    return False
                probe.input_text(device_id, code, timeout=10.0, expected_transport_id=transport)
                if not _safe_sleep(0.5, cancelled):
                    return False
                btn_2fa = _find_action_button(xml_cur, ("Далее", "Next", "Подтвердить", "Verify"))
                if btn_2fa:
                    if btn_2fa[1] >= int(screen_h * 0.65) and _is_keyboard_active(probe, device_id, transport):
                        probe.input_key(device_id, 4, timeout=6.0, expected_transport_id=transport)
                        if not _safe_sleep(0.4, cancelled):
                            return False
                    probe.input_tap(device_id, btn_2fa[0], btn_2fa[1], timeout=6.0, expected_transport_id=transport)
                else:
                    probe.input_key(device_id, 66, timeout=6.0, expected_transport_id=transport)
                if not _safe_sleep(4.0, cancelled):
                    return False
                continue
            status_2fa, xml_after_2fa = _wait_for_human_checkpoint(
                probe, device_id, transport,
                account_login=account.login,
                reason="2fa",
                code=AUTH_2FA_REQUIRED,
                human_message=(
                    f"Запрошен код 2FA для {account.login} (ключ в Хранилище не указан). "
                    "Подтвердите вход на телефоне — скрипт автоматически продолжит."
                ),
                auth_route=auth_route,
                notifier=notifier,
                cancelled=cancelled,
                is_still_checkpoint=lambda x: any(kw in x.lower() for kw in _2FA_KEYWORDS),
                screen_h=screen_h,
                checkpoint_dir=checkpoint_dir,
            )
            if status_2fa == "cancelled":
                return False
            if status_2fa == "signed_in":
                return True
            xml_pending = xml_after_2fa
            continue
        if _is_challenge_screen(xml_cur):
            status_ch, xml_after_ch = _wait_for_human_checkpoint(
                probe, device_id, transport,
                account_login=account.login,
                reason="challenge",
                code=AUTH_CHALLENGE_REQUIRED,
                human_message=(
                    f"Google запросил капчу/проверку телефона для {account.login}. "
                    "Пройдите проверку на телефоне — сценарий продолжит с этого места."
                ),
                auth_route=auth_route,
                notifier=notifier,
                cancelled=cancelled,
                is_still_checkpoint=_is_challenge_screen,
                screen_h=screen_h,
                checkpoint_dir=checkpoint_dir,
            )
            if status_ch == "cancelled":
                return False
            if status_ch == "signed_in":
                return True
            xml_pending = xml_after_ch
            continue
        consent_btn = _find_action_button(xml_cur, _CONSENT_BUTTONS)
        if consent_btn:
            probe.input_tap(device_id, consent_btn[0], consent_btn[1], timeout=6.0, expected_transport_id=transport)
            if not _safe_sleep(2.5, cancelled):
                return False
            continue
        break

    # --- Этап 5: Строгая проверка, что целевой аккаунт действительно вошёл в систему и в Chrome ---
    if auth_route == "android_settings":
        final_accounts = _get_google_accounts(probe, device_id, transport)
        if not _has_google_account(final_accounts, account.login):
            notifier.send(
                f"🚨 [{device_id}] Не удалось подтвердить вход в Google-аккаунт {account.login} "
                f"(текущие аккаунты на телефоне: {', '.join(final_accounts) or 'нет'})."
            )
            raise ProbeError(AUTH_NOT_CONFIRMED)
    return _ensure_browser_google_account(
        probe, device_id, transport, account,
        totp_secret=totp_secret, notifier=notifier, cancelled=cancelled,
        screen_w=screen_w, screen_h=screen_h, checkpoint_dir=checkpoint_dir,
    )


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
    session_minutes: int | None = None,
    auth_route: str = "android_settings",
    strict_env: bool = True,
    force_session: bool = False,
    tg_notify: bool = True,
    network_service: NetworkService | None = None,
    plan_store: GoogleWarmupPlanStore | None = None,
    notifier: TelegramNotifier | None = None,
    cancelled: Callable[[], bool],
    on_step: Callable[[dict], None] | None = None,
) -> dict:
    """Многодневный прогрев Google-аккаунта с автопродолжением, 2FA, контролем IP и алертами в Telegram."""
    if cancelled():
        return {"device_id": device_id, "route": "usb", "status": "cancelled", "safe_retry": True}

    clean_region = (region or "US").strip().upper()
    profile = REGION_PROFILES.get(clean_region)
    if profile is None:
        return {"device_id": device_id, "route": "usb", "status": "failed", "code": PROBE_FAILED, "safe_retry": True}

    days_goal = max(1, min(365, int(target_days)))
    clean_auth_route = (auth_route or "android_settings").strip().lower()
    plans = plan_store or GoogleWarmupPlanStore()
    tg = notifier if notifier is not None else TelegramNotifier(enabled=tg_notify)
    steps: list[dict] = []
    result: dict = {"device_id": device_id, "route": "usb", "steps": steps, "safe_retry": True}
    if tg_notify and not tg.enabled and getattr(tg, "last_error", None):
        result["telegram_warning"] = tg.last_error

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
            auth_route=clean_auth_route,
            strict_env=strict_env,
            tg_notify=tg_notify,
            force_session=force_session,
        ),
    )
    if plan_info is None:
        return result
    current_day, rule, already_completed = plan_info
    minutes_goal = max(1, min(60, int(session_minutes))) if session_minutes is not None else rule.session_minutes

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
        f"День {current_day}/{days_goal} ({rule.phase}, ~{minutes_goal} мин)."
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
            checkpoint_dir=plans._path.parent,
        ),
    ):
        return result

    # 8. Постоянный контроль IP и активного аккаунта во время прогрева
    def guard_ip_and_account() -> None:
        # 8.1 Контроль IP (с ситуативной паузой на восстановление при сбое)
        ip_ok = False
        for attempt in range(4):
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

    # 9. Длительный многофазный прогрев на основе правил текущего дня
    def check_age_gate(context_label: str) -> bool:
        xml_gate = _dump_ui(probe, device_id, transport)
        if not _is_age_verification_screen(xml_gate):
            return True
        status_age, _ = _wait_for_human_checkpoint(
            probe, device_id, transport,
            account_login=account.login,
            reason="age_verification",
            code=AGE_VERIFICATION_REQUIRED,
            human_message=(
                f"Google/YouTube ({profile.code}) запросил подтверждение возраста 18+ при {context_label} "
                f"для {account.login}. Пройдите проверку (карта/ID/селфи) — сценарий продолжит."
            ),
            auth_route=clean_auth_route,
            notifier=tg,
            cancelled=cancelled,
            is_still_checkpoint=_is_age_verification_screen,
            screen_h=screen_h,
            checkpoint_dir=plans._path.parent,
        )
        return status_age != "cancelled"

    def perform_heavy_day_warmup() -> bool:
        screen_w, screen_h = _get_screen_dimensions(probe, device_id, transport)
        session_deadline = time.monotonic() + minutes_goal * 60.0
        topics = list(profile.search_topics)
        random.shuffle(topics)
        topic_idx = 0
        yt_topics = list(profile.youtube_topics or profile.search_topics)
        random.shuffle(yt_topics)
        yt_idx = 0
        maps_list = list(profile.maps_queries or (profile.maps_query,))
        random.shuffle(maps_list)
        maps_idx = 0

        while True:
            if cancelled():
                return False

            guard_ip_and_account()
            if cancelled():
                return False

            # Фаза А: Взрослый поиск в Google (финансы/налоги/экономика/недвижимость) + чтение сайта
            query = topics[topic_idx % len(topics)]
            topic_idx += 1
            search_url = f"https://www.google.com/search?hl={profile.hl}&gl={profile.gl}&q={quote_plus(query)}"
            probe.open_url(device_id, search_url, package=browser_pkg, timeout=8.0, expected_transport_id=transport)
            if not _safe_sleep(random.uniform(3.0, 5.0), cancelled):
                return False
            _dismiss_eu_consent_or_dma(probe, device_id, transport, cancelled=cancelled)
            if not check_age_gate("поиске Google"):
                return False

            for _ in range(2):
                if cancelled():
                    return False
                sx = random.randint(int(screen_w * 0.4), int(screen_w * 0.65))
                sy = random.randint(int(screen_h * 0.72), int(screen_h * 0.85))
                ey = random.randint(int(screen_h * 0.28), int(screen_h * 0.42))
                probe.input_swipe(
                    device_id, sx, sy, sx + random.randint(-25, 25), ey,
                    duration_ms=random.randint(300, 550), timeout=8.0, expected_transport_id=transport,
                )
                if not _safe_sleep(random.uniform(2.5, 4.5), cancelled):
                    return False

            link_x = random.randint(int(screen_w * 0.25), int(screen_w * 0.68))
            link_y = random.randint(int(screen_h * 0.35), int(screen_h * 0.62))
            probe.input_tap(device_id, link_x, link_y, timeout=8.0, expected_transport_id=transport)
            if not _safe_sleep(random.uniform(4.0, 7.0), cancelled):
                return False
            probe.input_swipe(
                device_id,
                screen_w // 2, int(screen_h * 0.75), screen_w // 2, int(screen_h * 0.32),
                duration_ms=420, timeout=8.0, expected_transport_id=transport,
            )
            if not _safe_sleep(random.uniform(3.0, 6.0), cancelled):
                return False
            probe.input_key(device_id, 4, timeout=8.0, expected_transport_id=transport)
            if not _safe_sleep(1.5, cancelled):
                return False

            # Фаза Б: Google News (начиная со 2-го дня)
            if rule.visit_news and time.monotonic() < session_deadline:
                news_url = f"https://news.google.com/?hl={profile.locale}&gl={profile.code}&ceid={profile.ceid}"
                probe.open_url(device_id, news_url, package=browser_pkg, timeout=8.0, expected_transport_id=transport)
                if not _safe_sleep(random.uniform(4.0, 6.5), cancelled):
                    return False
                _dismiss_eu_consent_or_dma(probe, device_id, transport, cancelled=cancelled)
                probe.input_swipe(
                    device_id,
                    screen_w // 2, int(screen_h * 0.75), screen_w // 2, int(screen_h * 0.30),
                    duration_ms=450, timeout=8.0, expected_transport_id=transport,
                )
                if not _safe_sleep(random.uniform(3.0, 5.0), cancelled):
                    return False

            # Фаза В: YouTube — поиск взрослой тематики и просмотр длинного ролика (начиная с 4-го дня)
            if rule.visit_youtube and time.monotonic() < session_deadline:
                yt_query = yt_topics[yt_idx % len(yt_topics)]
                yt_idx += 1
                yt_search_url = (
                    f"https://www.youtube.com/results?search_query={quote_plus(yt_query)}"
                    f"&hl={profile.hl}&gl={profile.code}"
                )
                has_yt = probe.package_installed(
                    device_id, package="com.google.android.youtube", timeout=5.0, expected_transport_id=transport,
                )
                if has_yt:
                    probe.launch_app(device_id, "com.google.android.youtube", timeout=8.0, expected_transport_id=transport)
                    if not _safe_sleep(random.uniform(3.0, 5.0), cancelled):
                        return False
                    _select_target_account_in_app(probe, device_id, transport, account.login, cancelled=cancelled)
                    probe.open_url(
                        device_id, yt_search_url, package="com.google.android.youtube",
                        timeout=8.0, expected_transport_id=transport,
                    )
                else:
                    probe.open_url(device_id, yt_search_url, package=browser_pkg, timeout=8.0, expected_transport_id=transport)
                if not _safe_sleep(random.uniform(4.0, 6.5), cancelled):
                    return False
                _dismiss_eu_consent_or_dma(probe, device_id, transport, cancelled=cancelled)
                if not check_age_gate("просмотре YouTube"):
                    return False
                probe.input_swipe(
                    device_id,
                    screen_w // 2, int(screen_h * 0.72), screen_w // 2, int(screen_h * 0.36),
                    duration_ms=380, timeout=8.0, expected_transport_id=transport,
                )
                if not _safe_sleep(random.uniform(1.5, 2.5), cancelled):
                    return False
                vid_x = random.randint(int(screen_w * 0.30), int(screen_w * 0.65))
                vid_y = random.randint(int(screen_h * 0.30), int(screen_h * 0.52))
                probe.input_tap(device_id, vid_x, vid_y, timeout=8.0, expected_transport_id=transport)
                watch_budget = max(1.0, session_deadline - time.monotonic())
                watch_seconds = min(random.uniform(14.0, 24.0), watch_budget)
                if not _safe_sleep(watch_seconds, cancelled):
                    return False
                if not check_age_gate("открытии видео YouTube"):
                    return False
                probe.input_swipe(
                    device_id,
                    screen_w // 2, int(screen_h * 0.75), screen_w // 2, int(screen_h * 0.32),
                    duration_ms=400, timeout=8.0, expected_transport_id=transport,
                )
                if not _safe_sleep(random.uniform(2.5, 4.5), cancelled):
                    return False

            # Фаза Г: Google Maps — взрослые бытовые маршруты/организации (начиная с 4-го дня)
            if rule.visit_maps and time.monotonic() < session_deadline:
                maps_q = maps_list[maps_idx % len(maps_list)]
                maps_idx += 1
                maps_url = f"https://www.google.com/maps/search/{quote_plus(maps_q.replace('+', ' '))}/?hl={profile.hl}"
                probe.open_url(device_id, maps_url, package=browser_pkg, timeout=8.0, expected_transport_id=transport)
                if not _safe_sleep(random.uniform(4.0, 6.5), cancelled):
                    return False
                _dismiss_eu_consent_or_dma(probe, device_id, transport, cancelled=cancelled)

            # Фаза Д: Gmail (начиная с 7-го дня)
            if rule.visit_gmail and time.monotonic() < session_deadline:
                if probe.package_installed(
                    device_id, package="com.google.android.gm", timeout=5.0, expected_transport_id=transport,
                ):
                    probe.launch_app(device_id, "com.google.android.gm", timeout=8.0, expected_transport_id=transport)
                    if not _safe_sleep(random.uniform(4.0, 6.5), cancelled):
                        return False
                    _select_target_account_in_app(probe, device_id, transport, account.login, cancelled=cancelled)
                    probe.input_swipe(
                        device_id,
                        screen_w // 2, int(screen_h * 0.70), screen_w // 2, int(screen_h * 0.30),
                        duration_ms=380, timeout=8.0, expected_transport_id=transport,
                    )
                    if not _safe_sleep(random.uniform(2.5, 4.5), cancelled):
                        return False

            # Фаза Е: Google Play витрина (начиная с 15-го дня)
            if rule.visit_play_store and time.monotonic() < session_deadline:
                if probe.package_installed(
                    device_id, package="com.android.vending", timeout=5.0, expected_transport_id=transport,
                ):
                    probe.launch_app(device_id, "com.android.vending", timeout=8.0, expected_transport_id=transport)
                    if not _safe_sleep(random.uniform(4.0, 6.5), cancelled):
                        return False
                    _select_target_account_in_app(probe, device_id, transport, account.login, cancelled=cancelled)
                    probe.input_swipe(
                        device_id,
                        screen_w // 2, int(screen_h * 0.72), screen_w // 2, int(screen_h * 0.32),
                        duration_ms=420, timeout=8.0, expected_transport_id=transport,
                    )
                    if not _safe_sleep(random.uniform(2.5, 4.5), cancelled):
                        return False

            if time.monotonic() >= session_deadline:
                break

        saved_plan = plans.record_session(
            account_entry_id,
            device_id=device_id,
            region=profile.code,
            target_days=days_goal,
            day=current_day,
            phase=rule.phase,
            already_completed=already_completed,
            auth_route=clean_auth_route,
            strict_env=strict_env,
            tg_notify=tg_notify,
        )
        if saved_plan.get("status") == "completed":
            tg.send(
                f"🏁 [{device_id}] Прогрев Google ({profile.code}) полностью завершён: "
                f"{days_goal}/{days_goal} дней!"
            )
        else:
            tg.send(
                f"✅ [{device_id}] День {current_day}/{days_goal} прогрева Google ({profile.code}) завершён! "
                "Следующий день запустится автоматически."
            )
        return True

    warmup_ok = evaluate(STEP_WARMUP, perform_heavy_day_warmup)
    if cancelled():
        result["status"] = "cancelled"
    elif warmup_ok:
        result["status"] = "succeeded"
    return result


def dispatch_due_warmup_plans(
    journal_path: str | Path,
    *,
    adb_path: str | None,
    ready_devices: dict[str, tuple[str, str | None]],
    busy_serials: set[str] | None = None,
    plans_path: str | Path | None = None,
    now: datetime | None = None,
    starter: Callable[..., str] | None = None,
    env_overrides_by_serial: dict[str, dict[str, str]] | None = None,
    errors_out: dict[str, str] | None = None,
) -> list[str]:
    """Автоматически запускает очередной день для многодневных планов прогрева на готовых USB-телефонах."""
    if not ready_devices:
        return []
    journal = Path(journal_path).expanduser().resolve()
    store_path = Path(plans_path).expanduser() if plans_path is not None else journal.with_name("google_warmup_plans.json")
    try:
        due = GoogleWarmupPlanStore(store_path).due_plans(now=now)
    except WarmupPlanStoreError as exc:
        _LOG.warning("Не удалось прочитать планы прогрева: %s", exc)
        return []
    if not due:
        return []

    from desktop.run_history import RunHistoryError, list_scenario_activity
    from desktop.scenario_worker import start_run

    busy = set(busy_serials or ())
    active_accounts: set[str] = set()
    latest_by_plan: dict[tuple[str, str], dict] = {}
    try:
        active_runs, latest_by_plan = list_scenario_activity(
            journal, plan_accounts={str(plan["account_entry_id"]) for plan in due},
        )
        for run in active_runs:
            for dev in run.get("devices", ()):
                busy.add(dev)
            if run.get("account_entry_id"):
                active_accounts.add(str(run["account_entry_id"]))
    except RunHistoryError:
        pass

    current_utc = now if now is not None else datetime.now(timezone.utc)
    if current_utc.tzinfo is None:
        current_utc = current_utc.replace(tzinfo=timezone.utc)
    today_str = current_utc.astimezone().date().isoformat()

    launch = starter or start_run
    launched_ids: list[str] = []
    for plan in due:
        account_id = str(plan["account_entry_id"])
        serial = str(plan["device_id"])
        if account_id in active_accounts or serial in busy or serial not in ready_devices:
            continue
        recent = latest_by_plan.get((account_id, serial))
        if (
            recent
            and recent.get("status") in {"failed", "partial"}
            and recent.get("code") != "WARMUP_DAY_COOLDOWN"
            and recent.get("created_at") is not None
        ):
            recent_day = datetime.fromtimestamp(float(recent["created_at"]) / 1000.0).astimezone().date().isoformat()
            if recent_day == today_str:
                if errors_out is not None:
                    errors_out[serial] = "Предыдущая попытка сегодня завершилась сбоем — откройте отчёт или нажмите «Запустить день»."
                continue
        transport_id, adb_instance = ready_devices[serial]
        if not adb_instance:
            msg = "ADB не подтвердил экземпляр USB-сервера."
            _LOG.warning("Автозапуск для %s отложен: %s", serial, msg)
            if errors_out is not None:
                errors_out[serial] = msg
            continue
        next_day = int(plan.get("completed_days", 0)) + 1
        exec_plan: dict = {"route": "usb", "excluded": [], "adb_server_instance": adb_instance}
        request_id = f"warmup-plan-{account_id}-d{next_day}-{today_str}"
        extra_env = env_overrides_by_serial.get(serial) if env_overrides_by_serial else None
        extra_kw: dict = {"env_overrides": extra_env} if extra_env else {}
        try:
            run_id = launch(
                journal,
                [serial],
                scenario="google_warmup",
                request_id=request_id,
                adb_path=adb_path,
                transport_ids={serial: transport_id},
                execution_plan=exec_plan,
                account_entry_id=account_id,
                region=str(plan.get("region") or "US"),
                target_days=int(plan.get("target_days") or 7),
                auth_route=str(plan.get("auth_route") or "android_settings"),
                strict_env=bool(plan.get("strict_env", True)),
                tg_notify=bool(plan.get("tg_notify", True)),
                **extra_kw,
            )
        except (OSError, RuntimeError, sqlite3.Error, ValueError) as exc:
            _LOG.warning("Автозапуск дня %s для %s отложен: %s", next_day, serial, exc)
            if errors_out is not None:
                errors_out[serial] = str(exc)
            continue
        launched_ids.append(run_id)
        busy.add(serial)
        active_accounts.add(account_id)
    return launched_ids
