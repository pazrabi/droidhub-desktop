//! Многодневный прогрев Google-аккаунта с 2FA, контролем IP, аккаунта и обстановки.

use crate::google_warmup_store::{
    clear_checkpoint, consume_checkpoint_resumed, write_checkpoint, PlanError, PlanStore,
};
use crate::warmup_helpers::{
    detect_other_google_emails, extract_active_account_email, extract_content_edit_texts,
    find_account_avatar_button, find_action_button, find_anr_dismiss_button, generate_totp_code,
    is_anr_or_crash_dialog, is_appeal_confirmation_screen, localized_country_names,
    parse_country_association, parse_google_accounts, parse_screen_dimensions, url_encode_query,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Публичные константы шагов и кодов ошибок.
// ---------------------------------------------------------------------------

pub const STEP_TRANSPORT: &str = "transport";
pub const STEP_ACCOUNT_LOOKUP: &str = "account_lookup";
pub const STEP_PLAN_CHECK: &str = "plan_check";
pub const STEP_NETWORK_PREFLIGHT: &str = "network_preflight";
pub const STEP_ENV_CHECK: &str = "env_check";
pub const STEP_APP_LAUNCH: &str = "app_launch";
pub const STEP_AUTH: &str = "auth";
pub const STEP_REGION_CHECK: &str = "region_check";
pub const STEP_REGION_APPEAL: &str = "region_appeal";
pub const STEP_WARMUP: &str = "warmup";

pub const COUNTRY_ASSOCIATION_URL: &str =
    "https://policies.google.com/country-association-form?source=policies-site&pageId=none";

const SWITCH_ACCOUNT_BUTTONS: &[&str] = &[
    "Switch account",
    "Сменить аккаунт",
    "Konto wechseln",
    "Changer de compte",
    "Ander account",
    "Przełącz konto",
    "Смяна на профила",
    "Hesap değiştir",
];

const YOUTUBE_PROFILE_TAB_BUTTONS: &[&str] = &[
    "You",
    "Вы",
    "Mein YouTube",
    "Vous",
    "Jij",
    "Ty",
    "Вие",
    "Siz",
];

const APPEAL_REASON_BUTTONS: &[&str] = &[
    "I permanently live in",
    "I live in",
    "My country is wrong",
    "This country is incorrect",
    "Permanent residence",
    "Moved permanently",
    "Я постоянно живу",
    "Неверная страна",
    "Переехал навсегда",
    "Ich lebe dauerhaft",
    "Falsches Land",
    "Je vis en permanence",
    "Pays incorrect",
    "Ik woon permanent",
    "Verkeerd land",
    "Mieszkam na stałe",
    "Другое",
    "Other",
];

const APPEAL_SUBMIT_BUTTONS: &[&str] = &[
    "Submit",
    "Send",
    "Request change",
    "Send request",
    "Отправить",
    "Подать заявку",
    "Absenden",
    "Senden",
    "Envoyer",
    "Soumettre",
    "Verzenden",
    "Prześlij",
    "Wyślij",
    "Изпрати",
    "Gönder",
];

const GOOGLE_ACCOUNT_SCREEN_MARKERS: &[&str] = &[
    "accounts.google",
    "myaccount.google",
    "choose an account",
    "select an account",
    "выберите аккаунт",
    "konto auswählen",
    "choisir un compte",
    "kies een account",
    "wybierz konto",
];

pub const PROBE_FAILED: &str = "PROBE_FAILED";
pub const USB_SESSION_CHANGED: &str = "USB_SESSION_CHANGED";
pub const USB_DISCONNECTED: &str = "USB_DISCONNECTED";
pub const ADB_UNAUTHORIZED: &str = "ADB_UNAUTHORIZED";
pub const ACCOUNT_NOT_ASSIGNED: &str = "ACCOUNT_NOT_ASSIGNED";
pub const NETWORK_COUNTRY_MISMATCH: &str = "NETWORK_COUNTRY_MISMATCH";
pub const ENV_MISMATCH: &str = "ENV_MISMATCH";
pub const WARMUP_DAY_COOLDOWN: &str = "WARMUP_DAY_COOLDOWN";
pub const WARMUP_REGION_LOCKED: &str = "WARMUP_REGION_LOCKED";
pub const WARMUP_DEVICE_MISMATCH: &str = "WARMUP_DEVICE_MISMATCH";
pub const AUTH_NOT_CONFIRMED: &str = "AUTH_NOT_CONFIRMED";
pub const AUTH_2FA_REQUIRED: &str = "AUTH_2FA_REQUIRED";
pub const AUTH_CHALLENGE_REQUIRED: &str = "AUTH_CHALLENGE_REQUIRED";
pub const AGE_VERIFICATION_REQUIRED: &str = "AGE_VERIFICATION_REQUIRED";
pub const ACCOUNT_MISMATCH: &str = "ACCOUNT_MISMATCH";
pub const WARMUP_PLAN_PAUSED: &str = "WARMUP_PLAN_PAUSED";
pub const CANCELLED: &str = "CANCELLED";

const INPUT_OUTCOME_UNKNOWN: &str = "INPUT_OUTCOME_UNKNOWN";
const INPUT_BUSY_OR_PENDING: &str = "INPUT_BUSY_OR_PENDING";
const INPUT_JOURNAL_FAILED: &str = "INPUT_JOURNAL_FAILED";

// ---------------------------------------------------------------------------
// Ключевые слова UI.
// ---------------------------------------------------------------------------

const LOADING_KEYWORDS: &[&str] = &[
    "checking info",
    "проверка",
    "one moment",
    "подождите",
    "just a sec",
    "секунду",
];

const LOCK_SCREEN_KEYWORDS: &[&str] = &[
    "confirmdevicecredential",
    "confirmlock",
    "verify your pin",
    "enter your pin",
    "введите pin",
    "графический ключ",
];

const CHALLENGE_KEYWORDS: &[&str] = &[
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
];

const HUMAN_CHECKPOINT_TIMEOUT_SECONDS: f64 = 600.0;

const CHROME_FRE_BUTTONS: &[&str] = &[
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
];

const TWO_FA_KEYWORDS: &[&str] = &[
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
];

const PASSWORD_KEYWORDS: &[&str] = &[
    "enter your password",
    "введите пароль",
    "пароль",
    "password",
];

const CONSENT_BUTTONS: &[&str] = &[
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
];

const DMA_LINK_BUTTONS: &[&str] = &[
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
];

const EU_CONSENT_SCREEN_KEYWORDS: &[&str] = &[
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
];

const DMA_LINK_SCREEN_KEYWORDS: &[&str] = &[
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
];

const AGE_VERIFICATION_KEYWORDS: &[&str] = &[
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
];

// ---------------------------------------------------------------------------
// Региональные профили.
// ---------------------------------------------------------------------------

pub struct RegionProfile {
    pub code: &'static str,
    pub timezone: &'static str,
    pub allowed_timezones: &'static [&'static str],
    pub locale: &'static str,
    pub hl: &'static str,
    pub gl: &'static str,
    pub ceid: &'static str,
    pub search_topics: &'static [&'static str],
    pub maps_query: &'static str,
    pub youtube_topics: &'static [&'static str],
    pub maps_queries: &'static [&'static str],
}

const REGION_PROFILES: &[RegionProfile] = &[
    RegionProfile {
        code: "US",
        timezone: "America/New_York",
        allowed_timezones: &[
            "America/New_York",
            "America/Chicago",
            "America/Denver",
            "America/Los_Angeles",
            "America/Phoenix",
            "US/Eastern",
            "US/Central",
            "US/Mountain",
            "US/Pacific",
        ],
        locale: "en-US",
        hl: "en",
        gl: "us",
        ceid: "US:en",
        search_topics: &[
            "S&P 500 index fund comparison 2026",
            "mortgage refinance rates today US",
            "IRS tax deduction checklist homeowners",
            "auto insurance quote comparison tips",
            "Federal Reserve interest rate outlook",
            "home solar tax credit eligibility",
            "401k vs Roth IRA contribution limits 2026",
            "best business travel credit cards review",
        ],
        maps_query: "pharmacy+near+New+York",
        youtube_topics: &[
            "S&P 500 long term investing strategy 2026",
            "US housing market mortgage rates analysis",
            "Federal Reserve economy briefing today",
            "midsize SUV reliability comparison test",
            "small business tax planning tips US",
        ],
        maps_queries: &[
            "pharmacy+near+New+York",
            "hardware+store+near+New+York",
            "bank+branch+near+New+York",
            "dentist+near+New+York",
            "supermarket+near+New+York",
        ],
    },
    RegionProfile {
        code: "BG",
        timezone: "Europe/Sofia",
        allowed_timezones: &["Europe/Sofia", "EET"],
        locale: "bg-BG",
        hl: "bg",
        gl: "bg",
        ceid: "BG:bg",
        search_topics: &[
            "лихви по ипотечни кредити България 2026",
            "инвестиции в ETF за начинаещи",
            "данъчна декларация физически лица срокове",
            "гражданска отговорност застраховка сравнение",
            "икономически новини Европа и България днес",
            "цени на имоти София анализ 2026",
        ],
        maps_query: "аптека+София",
        youtube_topics: &[
            "инвестиции в акции и ETF България 2026",
            "анализ пазар на имоти София",
            "финансова грамотност личен бюджет",
            "тест драйв семеен автомобил хибрид",
            "икономически обзор новини България",
        ],
        maps_queries: &[
            "аптека+София",
            "строителен+магазин+София",
            "банков+клон+София",
            "зъболекар+София",
            "супермаркет+София",
        ],
    },
    RegionProfile {
        code: "DE",
        timezone: "Europe/Berlin",
        allowed_timezones: &["Europe/Berlin", "Europe/Busingen", "CET", "CEST"],
        locale: "de-DE",
        hl: "de",
        gl: "de",
        ceid: "DE:de",
        search_topics: &[
            "ETF Sparplan Vergleich 2026 Deutschland",
            "Steuererklärung Tipps Arbeitnehmer Homeoffice",
            "Baufinanzierung Zinsen aktuell Vergleich",
            "Tagesgeld Zinsen Vergleich deutsche Banken",
            "Kfz Versicherung Vergleich Tipps",
            "Wirtschaftsnachrichten EZB Leitzins heute",
            "Mietrecht Nebenkostenabrechnung prüfen",
            "Altersvorsorge Rente ETF Strategie",
        ],
        maps_query: "Apotheke+Berlin",
        youtube_topics: &[
            "ETF Portfolio für Anfänger Finanzfluss",
            "EZB Zinsen Immobilienmarkt Deutschland Analyse 2026",
            "Steuererklärung einfach erklärt Arbeitnehmer",
            "ADAC Autotest Familienwagen Langzeittest",
            "Tagesschau Wirtschaft und Börse Analyse",
        ],
        maps_queries: &[
            "Apotheke+Berlin",
            "Baumarkt+Berlin",
            "Sparkasse+Filiale+Berlin",
            "Zahnarzt+Berlin",
            "Supermarkt+Berlin",
        ],
    },
    RegionProfile {
        code: "NL",
        timezone: "Europe/Amsterdam",
        allowed_timezones: &["Europe/Amsterdam", "CET", "CEST"],
        locale: "nl-NL",
        hl: "nl",
        gl: "nl",
        ceid: "NL:nl",
        search_topics: &[
            "hypotheekrente vergelijken Nederland 2026",
            "beleggen in ETF indexfondsen uitleg",
            "belastingaangifte aftrekposten eigen huis",
            "autoverzekering vergelijken beste voorwaarden",
            "economie nieuws Nederland ECB rente vandaag",
            "spaarrente vergelijken Nederlandse banken 2026",
            "energielabel woning verduurzamen subsidie",
        ],
        maps_query: "Apotheek+Amsterdam",
        youtube_topics: &[
            "beleggen in ETF voor beginners Nederland",
            "woningmarkt Nederland hypotheekrente analyse 2026",
            "belastingaangifte tips aftrekposten",
            "ANWB autotest elektrische gezinsauto",
            "economie en financieel nieuws uitleg",
        ],
        maps_queries: &[
            "Apotheek+Amsterdam",
            "Bouwmarkt+Amsterdam",
            "Tandarts+Amsterdam",
            "Supermarkt+Amsterdam",
            "Tankstation+Amsterdam",
        ],
    },
    RegionProfile {
        code: "GB",
        timezone: "Europe/London",
        allowed_timezones: &["Europe/London", "GMT", "BST"],
        locale: "en-GB",
        hl: "en",
        gl: "gb",
        ceid: "GB:en",
        search_topics: &[
            "stocks and shares ISA rates UK 2026",
            "UK mortgage rates comparison today",
            "HMRC self assessment tax return deadlines",
            "car insurance renewal comparison tips UK",
            "Bank of England interest rate outlook 2026",
            "FTSE 100 economic news today",
            "workplace pension tax relief explained UK",
        ],
        maps_query: "Pharmacy+London",
        youtube_topics: &[
            "UK stocks and shares ISA explained 2026",
            "Bank of England interest rates housing market UK",
            "HMRC self assessment tax return tips",
            "What Car family SUV review UK",
            "Financial Times UK economy analysis",
        ],
        maps_queries: &[
            "Pharmacy+London",
            "Hardware+store+London",
            "Dentist+London",
            "Supermarket+London",
            "Accountant+London",
        ],
    },
    RegionProfile {
        code: "FR",
        timezone: "Europe/Paris",
        allowed_timezones: &["Europe/Paris", "CET", "CEST"],
        locale: "fr-FR",
        hl: "fr",
        gl: "fr",
        ceid: "FR:fr",
        search_topics: &[
            "placement financier PEA assurance vie 2026",
            "simulation credit immobilier taux France",
            "declaration impots revenus frais reels",
            "assurance auto comparatif devis France",
            "actualite economique France inflation BCE",
            "achat appartement frais de notaire calcul",
            "droit du travail conges payes reglementation",
        ],
        maps_query: "Pharmacie+Paris",
        youtube_topics: &[
            "investir en bourse PEA ETF France 2026",
            "marche immobilier France taux credit analyse",
            "optimiser ses impots sur le revenu France",
            "essai voiture hybride familiale auto moto",
            "journal economie finances analyse France",
        ],
        maps_queries: &[
            "Pharmacie+Paris",
            "Magasin+bricolage+Paris",
            "Agence+bancaire+Paris",
            "Dentiste+Paris",
            "Supermarche+Paris",
        ],
    },
    RegionProfile {
        code: "PL",
        timezone: "Europe/Warsaw",
        allowed_timezones: &["Europe/Warsaw", "CET", "CEST"],
        locale: "pl-PL",
        hl: "pl",
        gl: "pl",
        ceid: "PL:pl",
        search_topics: &[
            "kredyt hipoteczny oprocentowanie Polska 2026",
            "konto IKE IKZE inwestowanie ETF",
            "rozliczenie podatku PIT ulgi podatkowe",
            "ubezpieczenie samochodu OC AC porównanie",
            "wiadomości gospodarcze NBP stopy procentowe",
            "ceny mieszkań rynek pierwotny analiza",
        ],
        maps_query: "Apteka+Warszawa",
        youtube_topics: &[
            "inwestowanie w ETF IKE IKZE poradnik 2026",
            "rynek nieruchomości Polska kredyty analiza",
            "rozliczenie PIT podatki porady",
            "test samochodu rodzinnego motoryzacja",
            "wiadomości ekonomiczne biznes analiza",
        ],
        maps_queries: &[
            "Apteka+Warszawa",
            "Sklep+budowlany+Warszawa",
            "Oddział+banku+Warszawa",
            "Stomatolog+Warszawa",
            "Supermarket+Warszawa",
        ],
    },
    RegionProfile {
        code: "TR",
        timezone: "Europe/Istanbul",
        allowed_timezones: &["Europe/Istanbul", "TRT"],
        locale: "tr-TR",
        hl: "tr",
        gl: "tr",
        ceid: "TR:tr",
        search_topics: &[
            "mevduat faiz oranlari karsilastirma 2026",
            "yatirim fonlari ve borsa istanbul analizi",
            "kasko trafik sigortasi fiyat teklifi",
            "ekonomi haberleri merkez bankasi faiz karari",
            "konut kredisi hesaplama emlak piyasasi",
        ],
        maps_query: "Eczane+Istanbul",
        youtube_topics: &[
            "yatirim fonu ve portfoy yonetimi egitimi",
            "ekonomi ve piyasa analizi 2026",
            "otomobil test surusu aile araclari",
            "vergi ve finansal planlama rehberi",
        ],
        maps_queries: &[
            "Eczane+Istanbul",
            "Yapi+market+Istanbul",
            "Banka+subesi+Istanbul",
            "Dis+hekimi+Istanbul",
            "Supermarket+Istanbul",
        ],
    },
    RegionProfile {
        code: "CA",
        timezone: "America/Toronto",
        allowed_timezones: &[
            "America/Toronto",
            "America/Vancouver",
            "America/Edmonton",
            "America/Winnipeg",
            "America/Halifax",
            "Canada/Eastern",
            "Canada/Pacific",
        ],
        locale: "en-CA",
        hl: "en",
        gl: "ca",
        ceid: "CA:en",
        search_topics: &[
            "TFSA vs RRSP contribution limits Canada 2026",
            "Canadian mortgage renewal rates today",
            "CRA income tax filing deductions guide",
            "car insurance quotes comparison Ontario",
            "Bank of Canada interest rate news today",
        ],
        maps_query: "Pharmacy+Toronto",
        youtube_topics: &[
            "TFSA RRSP investing strategy Canada 2026",
            "Bank of Canada mortgage rates housing analysis",
            "CRA personal tax filing tips Canada",
            "SUV family vehicle winter review Canada",
        ],
        maps_queries: &[
            "Pharmacy+Toronto",
            "Hardware+store+Toronto",
            "Bank+branch+Toronto",
            "Dentist+Toronto",
            "Grocery+store+Toronto",
        ],
    },
];

/// Возвращает профиль региона по коду (без учёта регистра и пробелов).
pub fn region_profile(code: &str) -> Option<&'static RegionProfile> {
    let trimmed = code.trim();
    REGION_PROFILES
        .iter()
        .find(|profile| profile.code.eq_ignore_ascii_case(trimmed))
}

/// Список поддерживаемых кодов регионов.
pub fn supported_regions() -> &'static [&'static str] {
    &["US", "BG", "DE", "NL", "GB", "FR", "PL", "TR", "CA"]
}

// ---------------------------------------------------------------------------
// Типы аккаунта и настроек запуска.
// ---------------------------------------------------------------------------

pub struct AccountCredentials {
    pub login: zeroize::Zeroizing<String>,
    pub password: zeroize::Zeroizing<String>,
    pub totp_secret: Option<zeroize::Zeroizing<String>>,
}

pub struct WarmupOptions {
    pub account_entry_id: String,
    pub region: String,
    pub target_days: u32,
    pub session_minutes: Option<u32>,
    pub auth_route: String,
    pub strict_env: bool,
    pub force_session: bool,
    pub tg_notify: bool,
    pub human_checkpoint_timeout_secs: Option<u64>,
    pub run_mode: String,
}

impl Default for WarmupOptions {
    fn default() -> Self {
        Self {
            account_entry_id: String::new(),
            region: "US".to_owned(),
            target_days: 7,
            session_minutes: None,
            auth_route: "android_settings".to_owned(),
            strict_env: true,
            force_session: false,
            tg_notify: true,
            human_checkpoint_timeout_secs: None,
            run_mode: "hybrid".to_owned(),
        }
    }
}

/// Checks whether the given UTC time falls into the target region's nighttime sleep window (23:00–08:30).
pub fn is_region_nighttime(
    profile: &RegionProfile,
    now_utc: chrono::DateTime<chrono::Utc>,
) -> bool {
    let Ok(tz) = profile.timezone.parse::<chrono_tz::Tz>() else {
        return false;
    };
    let local = now_utc.with_timezone(&tz);
    use chrono::Timelike;
    let mins = local.hour() * 60 + local.minute();
    mins >= 23 * 60 || mins < 8 * 60 + 30
}

/// Computes the next morning wakeup timestamp (08:30 + random jitter) in the target region's timezone.
pub fn next_morning_utc(
    profile: &RegionProfile,
    now_utc: chrono::DateTime<chrono::Utc>,
) -> chrono::DateTime<chrono::Utc> {
    let jitter_mins = i64::from(rand_range(0, 40));
    let Ok(tz) = profile.timezone.parse::<chrono_tz::Tz>() else {
        return now_utc + chrono::Duration::hours(8) + chrono::Duration::minutes(jitter_mins);
    };
    use chrono::{TimeZone, Timelike};
    let local = now_utc.with_timezone(&tz);
    let mins = local.hour() * 60 + local.minute();
    let date = if mins < 8 * 60 + 30 {
        local.date_naive()
    } else {
        local
            .date_naive()
            .succ_opt()
            .unwrap_or_else(|| local.date_naive())
    };
    let target_naive = date
        .and_hms_opt(8, 30, 0)
        .unwrap_or_else(|| local.naive_local());
    let local_wake = tz
        .from_local_datetime(&target_naive)
        .earliest()
        .unwrap_or(local);
    local_wake.with_timezone(&chrono::Utc) + chrono::Duration::minutes(jitter_mins)
}

/// Returns `(next_wave_utc, is_night_sleep)` for continuous 24/7 mode.
pub fn next_wave_time_utc(
    profile: &RegionProfile,
    now_utc: chrono::DateTime<chrono::Utc>,
    day_done: bool,
) -> (chrono::DateTime<chrono::Utc>, bool) {
    next_wave_time_utc_smart(profile, now_utc, day_done, u32::from(!day_done))
}

/// Spreads remaining waves naturally across the target region's waking window
/// (until ~22:45 local time) with randomized pauses clamped to 40–240 minutes.
pub fn next_wave_time_utc_smart(
    profile: &RegionProfile,
    now_utc: chrono::DateTime<chrono::Utc>,
    day_done: bool,
    remaining_waves: u32,
) -> (chrono::DateTime<chrono::Utc>, bool) {
    use chrono::TimeZone;
    if day_done || remaining_waves == 0 || is_region_nighttime(profile, now_utc) {
        return (next_morning_utc(profile, now_utc), true);
    }
    let Ok(tz) = profile.timezone.parse::<chrono_tz::Tz>() else {
        let rest_mins = i64::from(rand_range(60, 180));
        return (now_utc + chrono::Duration::minutes(rest_mins), false);
    };
    let local = now_utc.with_timezone(&tz);
    let end_naive = local
        .date_naive()
        .and_hms_opt(22, 45, 0)
        .unwrap_or_else(|| local.naive_local());
    let end_utc = tz
        .from_local_datetime(&end_naive)
        .earliest()
        .map_or(now_utc, |dt| dt.with_timezone(&chrono::Utc));
    let waking_left_mins = (end_utc - now_utc).num_minutes();
    if waking_left_mins <= 40 {
        return (next_morning_utc(profile, now_utc), true);
    }
    let avg_gap = (waking_left_mins / (i64::from(remaining_waves) + 1)).clamp(40, 220);
    let low = ((avg_gap as f64) * 0.65).round() as u32;
    let high = ((avg_gap as f64) * 1.35).round() as u32;
    let rest_mins = i64::from(rand_range(low.clamp(40, 220), high.clamp(45, 240)));
    let candidate = now_utc + chrono::Duration::minutes(rest_mins);
    if is_region_nighttime(profile, candidate) {
        return (next_morning_utc(profile, candidate), true);
    }
    (candidate, false)
}

fn format_region_time(_profile: &RegionProfile, utc: chrono::DateTime<chrono::Utc>) -> String {
    utc.with_timezone(&chrono::Local)
        .format("%H:%M")
        .to_string()
}

// ---------------------------------------------------------------------------
// Абстракции устройства и окружения.
// ---------------------------------------------------------------------------

pub trait WarmupDevice {
    fn check_transport(&self) -> Result<(), &'static str>;
    fn shell(&self, cmd: &str, timeout_secs: u64) -> Result<String, &'static str>;
    fn write_env(&self, cmd: &str, action: &str) -> Result<(), &'static str>;
    fn input_tap(&self, x: u32, y: u32) -> Result<(), &'static str>;
    fn input_swipe(
        &self,
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        duration_ms: u32,
    ) -> Result<(), &'static str>;
    fn input_key(&self, key: u32) -> Result<(), &'static str>;
    fn input_text(&self, text: &str) -> Result<(), &'static str>;
    fn launch_app(&self, package: &str) -> Result<(), &'static str>;
    fn open_url(&self, url: &str, package: Option<&str>) -> Result<(), &'static str>;
    fn package_installed(&self, package: &str) -> Result<bool, &'static str>;
    fn check_network(&self, region: &str, max_age_secs: i64) -> Result<(), &'static str>;
}

pub trait WarmupEnv {
    fn load_account(&self, entry_id: &str) -> Result<AccountCredentials, &'static str>;
    fn notify(&self, message: &str);
    fn sleep(&self, seconds: f64, cancelled: &dyn Fn() -> bool) -> bool;
    fn now_secs(&self) -> f64;
}

// ---------------------------------------------------------------------------
// Мелкие утилиты.
// ---------------------------------------------------------------------------

fn is_critical_error(code: &str) -> bool {
    matches!(
        code,
        USB_SESSION_CHANGED
            | USB_DISCONNECTED
            | ADB_UNAUTHORIZED
            | INPUT_OUTCOME_UNKNOWN
            | INPUT_BUSY_OR_PENDING
            | INPUT_JOURNAL_FAILED
            | "VPN_OFF"
            | CANCELLED
    )
}

fn normalize_locale(value: &str) -> String {
    value.trim().replace('_', "-").to_lowercase()
}

fn locale_matches(locale: &str, profile: &RegionProfile) -> bool {
    let normalized = normalize_locale(locale);
    let primary = normalized.split(',').next().unwrap_or("").trim().to_owned();
    if primary.is_empty() || primary == "null" {
        return false;
    }
    let expected_lang = profile
        .locale
        .split('-')
        .next()
        .unwrap_or("")
        .to_lowercase();
    primary == profile.locale.to_lowercase() || primary.starts_with(&format!("{expected_lang}-"))
}

fn safe_sleep(env: &dyn WarmupEnv, seconds: f64, cancelled: &dyn Fn() -> bool) -> bool {
    env.sleep(seconds.max(0.0), cancelled)
}

fn rand_below(bound: u32) -> u32 {
    if bound == 0 {
        return 0;
    }
    let mut bytes = [0u8; 4];
    let _ = getrandom::fill(&mut bytes);
    u32::from_le_bytes(bytes) % bound
}

fn rand_range(lo: u32, hi: u32) -> u32 {
    if hi <= lo {
        return lo;
    }
    lo + rand_below(hi - lo + 1)
}

fn rand_f64(lo: f64, hi: f64) -> f64 {
    let r = f64::from(rand_below(10_000)) / 10_000.0;
    lo + (hi - lo) * r
}

fn shuffle<T>(items: &mut [T]) {
    if items.len() < 2 {
        return;
    }
    for index in (1..items.len()).rev() {
        let swap_with = rand_below(index as u32 + 1) as usize;
        items.swap(index, swap_with);
    }
}

fn xml_lower(xml_text: &str) -> String {
    xml_text.to_lowercase()
}

fn contains_any(haystack_lower: &str, keywords: &[&str]) -> bool {
    keywords.iter().any(|kw| haystack_lower.contains(kw))
}

fn checkpoint_base_dir(plan_store: &PlanStore) -> PathBuf {
    plan_store
        .path()
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

// ---------------------------------------------------------------------------
// Чтение и выравнивание обстановки телефона.
// ---------------------------------------------------------------------------

fn read_device_env(device: &dyn WarmupDevice) -> Result<(String, String), &'static str> {
    let tz = device.shell("getprop persist.sys.timezone", 4)?;
    let sys_locale = device.shell("settings get system system_locales", 4)?;
    let mut locale = sys_locale.trim().to_owned();
    if locale.is_empty() || locale.eq_ignore_ascii_case("null") {
        let prop_locale = device.shell("getprop persist.sys.locale", 4)?;
        locale = prop_locale.trim().to_owned();
    }
    if locale.is_empty() {
        let prod_locale = device.shell("getprop ro.product.locale", 4)?;
        locale = prod_locale.trim().to_owned();
    }
    Ok((tz.trim().to_owned(), locale))
}

fn check_and_align_environment(
    device: &dyn WarmupDevice,
    profile: &RegionProfile,
    strict_env: bool,
) -> Result<Value, &'static str> {
    let (mut tz, mut locale) = read_device_env(device)?;
    let mut tz_ok = profile.allowed_timezones.contains(&tz.as_str());
    let mut locale_ok = locale_matches(&locale, profile);
    let mut changed = false;

    if !tz_ok {
        match device.write_env("settings put global auto_time_zone 0", "timezone_auto") {
            Ok(()) => match device.write_env(
                &format!("cmd alarm set-timezone {}", profile.timezone),
                "timezone_set",
            ) {
                Ok(()) => changed = true,
                Err(code) if is_critical_error(code) => return Err(code),
                Err(_) => {}
            },
            Err(code) if is_critical_error(code) => return Err(code),
            Err(_) => {}
        }
    }

    if !locale_ok {
        let r = device.write_env(
            &format!("settings put system system_locales {}", profile.locale),
            "locale_set",
        );
        match r {
            Ok(()) => changed = true,
            Err(code) if is_critical_error(code) => return Err(code),
            Err(_) => {}
        }
    }

    let time_fmt = if profile.code == "US" || profile.code == "CA" {
        "12"
    } else {
        "24"
    };
    let r = device.write_env(
        &format!("settings put system time_12_24 {time_fmt}"),
        "clock_set",
    );
    if let Err(code) = r {
        if is_critical_error(code) {
            return Err(code);
        }
    }

    if changed {
        let reread = read_device_env(device)?;
        tz = reread.0;
        locale = reread.1;
        tz_ok = profile.allowed_timezones.contains(&tz.as_str());
        locale_ok = locale_matches(&locale, profile);
    }

    if strict_env && (!tz_ok || !locale_ok) {
        return Err(ENV_MISMATCH);
    }

    Ok(json!({
        "timezone": tz,
        "timezone_ok": tz_ok,
        "locale": locale,
        "locale_ok": locale_ok,
        "time_format": time_fmt,
        "target_region": profile.code,
    }))
}

// ---------------------------------------------------------------------------
// UI-дамп и вспомогательные проверки экрана.
// ---------------------------------------------------------------------------

fn dump_ui(device: &dyn WarmupDevice) -> String {
    let res = (|| -> Result<String, &'static str> {
        device.shell("uiautomator dump /data/local/tmp/window_dump.xml", 8)?;
        device.shell("cat /data/local/tmp/window_dump.xml", 5)
    })();
    res.unwrap_or_default()
}

/// Ждёт завершения экранов загрузки Google ('Проверка...' / пустой WebView) и возвращает UI-дамп.
pub fn wait_and_dump_ui(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    cancelled: &dyn Fn() -> bool,
    timeout_secs: f64,
    screen_h: u32,
) -> String {
    let deadline = env.now_secs() + timeout_secs.max(0.0);
    let mut interactive_kws: Vec<&str> = Vec::new();
    interactive_kws.extend_from_slice(TWO_FA_KEYWORDS);
    interactive_kws.extend_from_slice(PASSWORD_KEYWORDS);
    interactive_kws.extend_from_slice(CHALLENGE_KEYWORDS);
    interactive_kws.extend_from_slice(LOCK_SCREEN_KEYWORDS);
    interactive_kws.extend_from_slice(CONSENT_BUTTONS);
    interactive_kws.extend_from_slice(&[
        "use another account",
        "добавить аккаунт",
        "сменить аккаунт",
        "choose an account",
        "выберите аккаунт",
        "forgot email",
        "забыли адрес",
    ]);
    loop {
        let xml_text = dump_ui(device);
        let lowered = xml_lower(&xml_text);
        let is_loading = contains_any(&lowered, LOADING_KEYWORDS);
        let has_input_or_button = !extract_content_edit_texts(&xml_text, screen_h).is_empty()
            || find_action_button(&xml_text, &["Далее", "Next", "Войти", "Sign in"]).is_some();
        let has_known_prompt = contains_any(&lowered, &interactive_kws);
        let blank_webview = (lowered.contains("webview") || lowered.contains("progressbar"))
            && !has_input_or_button
            && !has_known_prompt;
        if !xml_text.is_empty() && ((!is_loading && !blank_webview) || has_input_or_button) {
            return xml_text;
        }
        if env.now_secs() >= deadline || !safe_sleep(env, 1.2, cancelled) {
            return xml_text;
        }
    }
}

fn get_current_focus(device: &dyn WarmupDevice) -> String {
    let Ok(out) = device.shell("dumpsys window displays", 4) else {
        return String::new();
    };
    for line in out.lines() {
        if line.contains("mCurrentFocus=") || line.contains("mFocusedApp=") {
            return line.trim().to_owned();
        }
    }
    String::new()
}

fn is_auth_foreground_inner(device: &dyn WarmupDevice, auth_route: &str) -> bool {
    let focus = get_current_focus(device).to_lowercase();
    if focus.is_empty() {
        return true;
    }
    if ["searchlite", "quicksearchbox", "launcher"]
        .iter()
        .any(|bad| focus.contains(bad))
    {
        return false;
    }
    if auth_route == "android_settings" {
        return ["com.google.android.gms", "com.android.settings", "webview"]
            .iter()
            .any(|ok| focus.contains(ok));
    }
    ["chrome", "browser", "com.google.android.gms", "webview"]
        .iter()
        .any(|ok| focus.contains(ok))
}

/// Проверяет, что фокус не ушёл в лаунчер или глобальный поиск перед вводом логина/пароля.
pub fn is_auth_foreground(device: &dyn WarmupDevice, auth_route: &str) -> bool {
    is_auth_foreground_inner(device, auth_route)
}

/// Проверяет по `dumpsys input_method`, открыта ли экранная клавиатура.
pub fn is_keyboard_active(device: &dyn WarmupDevice) -> bool {
    let Ok(out) = device.shell("dumpsys input_method", 4) else {
        return false;
    };
    out.contains("mInputShown=true")
        || (out.contains("mServedInputConnectionWrapper") && out.contains("isActive=true"))
}

/// Проверяет, является ли экран капчей/проверкой личности.
pub fn is_challenge_screen(xml_text: &str) -> bool {
    let lowered = xml_text.to_lowercase();
    contains_any(&lowered, CHALLENGE_KEYWORDS)
}

/// Проверяет, является ли экран подтверждением возраста 18+.
pub fn is_age_verification_screen(xml_text: &str) -> bool {
    let lowered = xml_text.to_lowercase();
    contains_any(&lowered, AGE_VERIFICATION_KEYWORDS)
}

fn get_google_accounts(device: &dyn WarmupDevice) -> Vec<String> {
    let Ok(out) = device.shell("dumpsys account", 5) else {
        return Vec::new();
    };
    parse_google_accounts(&out)
}

fn has_google_account(accounts: &[String], target_email: &str) -> bool {
    let target_norm = target_email.trim().to_lowercase();
    accounts
        .iter()
        .any(|acc| acc.trim().to_lowercase() == target_norm)
}

fn screen_dimensions(device: &dyn WarmupDevice) -> (u32, u32) {
    match device.shell("wm size", 4) {
        Ok(out) => parse_screen_dimensions(&out),
        Err(_) => (720, 1600),
    }
}

fn tap_input_field(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    xml_text: &str,
    screen_w: u32,
    screen_h: u32,
    default_y_ratio: f64,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), &'static str> {
    let fields = extract_content_edit_texts(xml_text, screen_h);
    if let Some((x, y)) = fields.first() {
        device.input_tap(*x, *y)?;
        return Ok(());
    }
    if xml_text.contains("com.google.android.gms") || xml_text.contains("WebView") {
        let ratios = [
            default_y_ratio,
            (default_y_ratio + 0.06).min(0.50),
            (default_y_ratio + 0.12).max(0.38),
        ];
        for ratio in ratios {
            if cancelled() {
                return Ok(());
            }
            let x = screen_w / 2;
            let y = (f64::from(screen_h) * ratio) as u32;
            device.input_tap(x, y)?;
            if !safe_sleep(env, 0.4, cancelled) {
                return Ok(());
            }
            if is_keyboard_active(device) {
                return Ok(());
            }
        }
        return Ok(());
    }
    device.input_key(61)
}

// ---------------------------------------------------------------------------
// Авторизация Google: 2FA, капчи, чекпоинты и проверка браузера.
// ---------------------------------------------------------------------------

fn open_google_auth_entry(device: &dyn WarmupDevice, auth_route: &str) -> Result<(), &'static str> {
    if auth_route == "android_settings" {
        device.shell(
            "am start -W -a android.settings.ADD_ACCOUNT_SETTINGS --esa account_types com.google",
            8,
        )?;
        return Ok(());
    }
    let has_chrome = device.package_installed("com.android.chrome")?;
    let pkg = if has_chrome {
        Some("com.android.chrome")
    } else {
        None
    };
    device.open_url("https://accounts.google.com/AddSession", pkg)
}

fn handle_chrome_first_run(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), &'static str> {
    for _ in 0..3 {
        if cancelled() {
            return Ok(());
        }
        let xml_fre = dump_ui(device);
        let Some((x, y)) = find_action_button(&xml_fre, CHROME_FRE_BUTTONS) else {
            return Ok(());
        };
        device.input_tap(x, y)?;
        if !safe_sleep(env, 1.5, cancelled) {
            return Ok(());
        }
    }
    Ok(())
}

/// Закрывает GDPR/cookie-баннеры ЕС и подтверждает связку сервисов Google по DMA.
pub fn dismiss_eu_consent_or_dma(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    cancelled: &dyn Fn() -> bool,
    max_steps: usize,
) -> bool {
    dismiss_eu_consent_or_dma_checked(device, env, cancelled, max_steps).unwrap_or(false)
}

fn dismiss_eu_consent_or_dma_checked(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    cancelled: &dyn Fn() -> bool,
    max_steps: usize,
) -> Result<bool, &'static str> {
    let mut tapped_any = false;
    for _ in 0..max_steps {
        if cancelled() {
            return Ok(tapped_any);
        }
        let xml_cur = dump_ui(device);
        if xml_cur.trim().is_empty() {
            break;
        }
        let lowered = xml_lower(&xml_cur);
        let btn = if contains_any(&lowered, DMA_LINK_SCREEN_KEYWORDS) {
            find_action_button(&xml_cur, DMA_LINK_BUTTONS)
        } else if contains_any(&lowered, EU_CONSENT_SCREEN_KEYWORDS) {
            find_action_button(&xml_cur, CONSENT_BUTTONS)
        } else {
            None
        };
        let Some((x, y)) = btn else {
            break;
        };
        if let Err(code) = device.input_tap(x, y) {
            if is_critical_error(code) || code == "CANCELLED" {
                return Err(code);
            }
            return Ok(tapped_any);
        }
        tapped_any = true;
        if !safe_sleep(env, 1.5, cancelled) {
            return Ok(tapped_any);
        }
    }
    Ok(tapped_any)
}

/// Будит экран телефона, если он уснул, и делает лёгкий свайп разблокировки (если нет PIN).
fn ensure_screen_awake(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), &'static str> {
    let Ok(power) = device.shell("dumpsys power", 5) else {
        return Ok(());
    };
    let lower = power.to_lowercase();
    if lower.contains("mwakefulness=asleep") || lower.contains("mwakefulness=dozing") {
        device.input_key(224)?;
        if !safe_sleep(env, 0.8, cancelled) {
            return Ok(());
        }
        let (w, h) = screen_dimensions(device);
        device.input_swipe(
            w / 2,
            (f64::from(h) * 0.82) as u32,
            w / 2,
            (f64::from(h) * 0.28) as u32,
            300,
        )?;
        let _ = safe_sleep(env, 0.8, cancelled);
    }
    Ok(())
}

/// Закрывает системные диалоги Android ANR/crash, если приложение зависло.
fn dismiss_anr_if_present(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool, &'static str> {
    let xml = dump_ui(device);
    if !is_anr_or_crash_dialog(&xml) {
        return Ok(false);
    }
    if let Some((x, y)) = find_anr_dismiss_button(&xml) {
        if let Err(code) = device.input_tap(x, y) {
            if is_critical_error(code) || code == CANCELLED {
                return Err(code);
            }
            return Ok(false);
        }
        let _ = safe_sleep(env, 1.0, cancelled);
        return Ok(true);
    }
    Ok(false)
}

/// Устойчивый UI-дамп: при пустом ответе ждёт и закрывает возможный ANR-диалог.
fn robust_dump_ui(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    cancelled: &dyn Fn() -> bool,
) -> String {
    let first = dump_ui(device);
    if !first.trim().is_empty() && !is_anr_or_crash_dialog(&first) {
        return first;
    }
    if is_anr_or_crash_dialog(&first) {
        let _ = dismiss_anr_if_present(device, env, cancelled);
    } else if !safe_sleep(env, 0.9, cancelled) {
        return String::new();
    }
    dump_ui(device)
}

/// Формирует URL проверки региона строго через AccountChooser (без хардкода `/u/1/`).
pub fn country_association_chooser_url(account_login: &str) -> String {
    format!(
        "https://accounts.google.com/AccountChooser?Email={}&continue={}",
        url_encode_query(account_login.trim()),
        url_encode_query(COUNTRY_ASSOCIATION_URL),
    )
}

/// Если приложение (YouTube/Gmail/Play Store) показало выбор аккаунта — выбирает целевой.
pub fn select_target_account_in_app(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    account_login: &str,
    cancelled: &dyn Fn() -> bool,
) {
    let _ = select_target_account_in_app_checked(device, env, account_login, cancelled);
}

fn select_target_account_in_app_checked(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    account_login: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), &'static str> {
    if account_login.is_empty() || cancelled() {
        return Ok(());
    }
    let xml_app = robust_dump_ui(device, env, cancelled);
    if xml_app.trim().is_empty() {
        return Ok(());
    }
    let target_norm = account_login.trim().to_lowercase();
    if extract_active_account_email(&xml_app)
        .is_some_and(|active| active.to_lowercase() == target_norm)
    {
        let _ = dismiss_eu_consent_or_dma_checked(device, env, cancelled, 2)?;
        return Ok(());
    }
    let keywords = [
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
    ];
    if let Some((x, y)) = find_action_button(&xml_app, &keywords) {
        if let Err(code) = device.input_tap(x, y) {
            if is_critical_error(code) || code == "CANCELLED" {
                return Err(code);
            }
            return Ok(());
        }
        let _ = safe_sleep(env, 1.5, cancelled);
    }
    let _ = dismiss_eu_consent_or_dma_checked(device, env, cancelled, 2)?;
    Ok(())
}

/// Проверяет активный аккаунт в YouTube/Gmail/Play Store через аватар или вкладку профиля
/// и при несовпадении переключает именно на `account_login`.
fn verify_and_switch_account_in_app_checked(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    account_login: &str,
    app_kind: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), &'static str> {
    select_target_account_in_app_checked(device, env, account_login, cancelled)?;
    if account_login.is_empty() || cancelled() {
        return Ok(());
    }
    let target_norm = account_login.trim().to_lowercase();
    let (screen_w, screen_h) = screen_dimensions(device);
    let xml = robust_dump_ui(device, env, cancelled);
    if xml.trim().is_empty() {
        return Ok(());
    }
    let badge = extract_active_account_email(&xml);
    if badge
        .as_deref()
        .is_some_and(|e| e.to_lowercase() == target_norm)
    {
        return Ok(());
    }
    let foreign_badge = badge
        .as_deref()
        .is_some_and(|e| e.to_lowercase() != target_norm);
    let opener = if app_kind == "youtube" && !foreign_badge {
        find_action_button(&xml, YOUTUBE_PROFILE_TAB_BUTTONS)
            .or_else(|| find_account_avatar_button(&xml, screen_w, screen_h))
    } else {
        find_account_avatar_button(&xml, screen_w, screen_h)
    };
    let Some((ax, ay)) = opener else {
        return Ok(());
    };
    device.input_tap(ax, ay)?;
    if !safe_sleep(env, 1.5, cancelled) {
        return Ok(());
    }
    let mut xml_menu = robust_dump_ui(device, env, cancelled);
    if let Some((sx, sy)) = find_action_button(&xml_menu, SWITCH_ACCOUNT_BUTTONS) {
        device.input_tap(sx, sy)?;
        if !safe_sleep(env, 1.5, cancelled) {
            return Ok(());
        }
        xml_menu = robust_dump_ui(device, env, cancelled);
    }
    if let Some((tx, ty)) = find_action_button(&xml_menu, &[account_login]) {
        device.input_tap(tx, ty)?;
        let _ = safe_sleep(env, 2.0, cancelled);
    } else {
        let _ = device.input_key(4);
        let _ = safe_sleep(env, 0.8, cancelled);
    }
    Ok(())
}

enum CheckpointOutcome {
    SignedIn,
    Resumed(String),
    Cancelled,
}

struct CheckpointParams<'a> {
    device_id: &'a str,
    account_login: &'a str,
    reason: &'a str,
    code: &'static str,
    human_message: &'a str,
    auth_route: &'a str,
    screen_h: u32,
    base_dir: &'a Path,
    timeout: f64,
}

#[allow(clippy::too_many_arguments)]
fn wait_for_human_checkpoint(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    params: &CheckpointParams<'_>,
    cancelled: &dyn Fn() -> bool,
    is_still_checkpoint: &dyn Fn(&str) -> bool,
) -> Result<CheckpointOutcome, &'static str> {
    let wait_seconds = params.timeout.max(0.0);
    env.notify(&format!(
        "⏸ [{}] {}",
        params.device_id, params.human_message
    ));
    if write_checkpoint(
        params.base_dir,
        params.device_id,
        params.account_login,
        params.reason,
        params.code,
        params.human_message,
    )
    .is_err()
    {
        return Err(PROBE_FAILED);
    }
    let deadline = env.now_secs() + wait_seconds;
    let outcome = (|| -> Result<CheckpointOutcome, &'static str> {
        loop {
            if cancelled() {
                return Ok(CheckpointOutcome::Cancelled);
            }
            if env.now_secs() >= deadline {
                return Err(params.code);
            }
            for _ in 0..5 {
                if cancelled() || env.now_secs() >= deadline {
                    break;
                }
                if consume_checkpoint_resumed(params.base_dir, params.device_id) {
                    break;
                }
                if !safe_sleep(env, 0.5, cancelled) {
                    return Ok(CheckpointOutcome::Cancelled);
                }
            }
            if cancelled() {
                return Ok(CheckpointOutcome::Cancelled);
            }
            if matches!(params.reason, "lock_screen" | "challenge" | "2fa")
                && params.auth_route == "android_settings"
                && has_google_account(&get_google_accounts(device), params.account_login)
            {
                return Ok(CheckpointOutcome::SignedIn);
            }
            let xml_now = wait_and_dump_ui(device, env, cancelled, 10.0, params.screen_h);
            if cancelled() {
                return Ok(CheckpointOutcome::Cancelled);
            }
            if !xml_now.is_empty() && !is_still_checkpoint(&xml_now) {
                return Ok(CheckpointOutcome::Resumed(xml_now));
            }
            if env.now_secs() >= deadline {
                return Err(params.code);
            }
        }
    })();
    clear_checkpoint(params.base_dir, params.device_id);
    outcome
}

fn effective_checkpoint_timeout(override_secs: Option<f64>) -> f64 {
    override_secs.unwrap_or(HUMAN_CHECKPOINT_TIMEOUT_SECONDS)
}

#[derive(Clone, Copy)]
struct AuthContext<'a> {
    device_id: &'a str,
    auth_route: &'a str,
    base_dir: &'a Path,
    screen_w: u32,
    screen_h: u32,
    checkpoint_timeout: Option<f64>,
}

#[allow(clippy::too_many_arguments)]
fn ensure_browser_google_account(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    account: &AccountCredentials,
    totp_secret: Option<&str>,
    ctx: &AuthContext<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool, &'static str> {
    if account.login.is_empty() {
        return Ok(true);
    }
    let has_chrome = device.package_installed("com.android.chrome")?;
    let pkg = if has_chrome {
        Some("com.android.chrome")
    } else {
        None
    };
    device.open_url("https://myaccount.google.com/", pkg)?;
    if !safe_sleep(env, 2.5, cancelled) {
        return Ok(false);
    }
    handle_chrome_first_run(device, env, cancelled)?;
    let xml_browser = wait_and_dump_ui(device, env, cancelled, 12.0, ctx.screen_h);
    if xml_browser.trim().is_empty() {
        return Ok(true);
    }

    let lowered = xml_lower(&xml_browser);
    let target_present = lowered.contains(&account.login.to_lowercase());
    let wrong_emails: Vec<String> = detect_other_google_emails(&xml_browser, &account.login);
    let sign_in_btn = find_action_button(
        &xml_browser,
        &[
            "Войти",
            "Sign in",
            "Добавить аккаунт",
            "Use another account",
        ],
    );

    // Если Chrome показывает промо "Продолжить как <Target>" / включение синхронизации — подтверждаем в 1 тап
    if target_present && wrong_emails.is_empty() {
        let sync_hint = ["синхрониз", "sync", "продолжить как", "continue as"]
            .iter()
            .any(|hint| lowered.contains(hint));
        if sync_hint {
            let confirm_btn = find_action_button(
                &xml_browser,
                &[
                    "Продолжить",
                    "Continue",
                    "Да",
                    "Yes, I'm in",
                    "Включить",
                    account.login.as_str(),
                ],
            );
            if let Some((x, y)) = confirm_btn {
                device.input_tap(x, y)?;
                if !safe_sleep(env, 2.5, cancelled) {
                    return Ok(false);
                }
            }
        }
        if sign_in_btn.is_none() {
            return Ok(true);
        }
    }

    // Открываем AccountChooser — если аккаунт уже есть в Android GMS, достаточно выбрать его из списка
    let chooser_url =
        "https://accounts.google.com/AccountChooser?continue=https://myaccount.google.com/";
    device.open_url(chooser_url, pkg)?;
    if !safe_sleep(env, 3.0, cancelled) {
        return Ok(false);
    }
    let xml_chooser = wait_and_dump_ui(device, env, cancelled, 15.0, ctx.screen_h);
    let pick_btn = find_action_button(&xml_chooser, &[account.login.as_str()]);
    if let Some((x, y)) = pick_btn {
        device.input_tap(x, y)?;
        if !safe_sleep(env, 3.0, cancelled) {
            return Ok(false);
        }
        let mut xml_after = wait_and_dump_ui(device, env, cancelled, 15.0, ctx.screen_h);
        if is_challenge_screen(&xml_after) {
            let message = format!(
                "При переключении Chrome на {} появилась проверка/капча. \
                 Пройдите её на телефоне — скрипт продолжит автоматически.",
                account.login.as_str()
            );
            let params = CheckpointParams {
                device_id: ctx.device_id,
                account_login: &account.login,
                reason: "browser_account",
                code: AUTH_CHALLENGE_REQUIRED,
                human_message: &message,
                auth_route: "browser",
                screen_h: ctx.screen_h,
                base_dir: ctx.base_dir,
                timeout: effective_checkpoint_timeout(ctx.checkpoint_timeout),
            };
            match wait_for_human_checkpoint(device, env, &params, cancelled, &is_challenge_screen)?
            {
                CheckpointOutcome::Cancelled => return Ok(false),
                CheckpointOutcome::SignedIn => {}
                CheckpointOutcome::Resumed(xml) => xml_after = xml,
            }
        }
        let lowered_after = xml_lower(&xml_after);
        let has_edits = !extract_content_edit_texts(&xml_after, ctx.screen_h).is_empty();
        if !account.password.is_empty()
            && (contains_any(&lowered_after, PASSWORD_KEYWORDS)
                || (has_edits && !contains_any(&lowered_after, TWO_FA_KEYWORDS)))
        {
            tap_input_field(
                device,
                env,
                &xml_after,
                ctx.screen_w,
                ctx.screen_h,
                0.42,
                cancelled,
            )?;
            if !safe_sleep(env, 0.5, cancelled) {
                return Ok(false);
            }
            device.input_text(&account.password)?;
            if !safe_sleep(env, 0.5, cancelled) {
                return Ok(false);
            }
            let next_btn = find_action_button(
                &xml_after,
                &["Далее", "Next", "Войти", "Sign in", "Продолжить"],
            );
            if let Some((nx, ny)) = next_btn {
                if u64::from(ny) >= u64::from(ctx.screen_h) * 65 / 100 && is_keyboard_active(device)
                {
                    device.input_key(4)?;
                    if !safe_sleep(env, 0.4, cancelled) {
                        return Ok(false);
                    }
                }
                device.input_tap(nx, ny)?;
            } else {
                device.input_key(66)?;
            }
            if !safe_sleep(env, 3.5, cancelled) {
                return Ok(false);
            }
            xml_after = wait_and_dump_ui(device, env, cancelled, 12.0, ctx.screen_h);
        }
        let mut lowered_after = xml_lower(&xml_after);
        if contains_any(&lowered_after, TWO_FA_KEYWORDS) {
            if let Some(secret) = totp_secret {
                let code = generate_totp_code(secret, None, 30).map_err(|_| PROBE_FAILED)?;
                tap_input_field(
                    device,
                    env,
                    &xml_after,
                    ctx.screen_w,
                    ctx.screen_h,
                    0.42,
                    cancelled,
                )?;
                if !safe_sleep(env, 0.5, cancelled) {
                    return Ok(false);
                }
                device.input_text(&code)?;
                if !safe_sleep(env, 0.5, cancelled) {
                    return Ok(false);
                }
                let btn_2fa =
                    find_action_button(&xml_after, &["Далее", "Next", "Подтвердить", "Verify"]);
                if let Some((bx, by)) = btn_2fa {
                    device.input_tap(bx, by)?;
                } else {
                    device.input_key(66)?;
                }
                if !safe_sleep(env, 3.5, cancelled) {
                    return Ok(false);
                }
                lowered_after = xml_lower(&xml_after);
            }
        }
        let mut confirm_keywords: Vec<&str> = Vec::new();
        confirm_keywords.extend_from_slice(DMA_LINK_BUTTONS);
        confirm_keywords.extend_from_slice(CONSENT_BUTTONS);
        let _ = lowered_after;
        if let Some((cx, cy)) = find_action_button(&xml_after, &confirm_keywords) {
            device.input_tap(cx, cy)?;
            if !safe_sleep(env, 2.5, cancelled) {
                return Ok(false);
            }
        }
    }

    device.open_url("https://myaccount.google.com/", pkg)?;
    if !safe_sleep(env, 2.5, cancelled) {
        return Ok(false);
    }
    let _ = dismiss_eu_consent_or_dma_checked(device, env, cancelled, 3)?;
    let xml_verify = wait_and_dump_ui(device, env, cancelled, 12.0, ctx.screen_h);
    if xml_verify.trim().is_empty() {
        return Ok(true);
    }
    let lowered_verify = xml_lower(&xml_verify);
    let wrong_after = detect_other_google_emails(&xml_verify, &account.login);
    let signed_out = !lowered_verify.contains(&account.login.to_lowercase())
        && find_action_button(&xml_verify, &["Войти", "Sign in"]).is_some();
    if (!wrong_after.is_empty() && !lowered_verify.contains(&account.login.to_lowercase()))
        || signed_out
    {
        let list = if wrong_after.is_empty() {
            "не выполнен вход".to_owned()
        } else {
            wrong_after.join(", ")
        };
        let message = format!(
            "❌ В Chrome активен другой аккаунт ({list}) вместо {}. \
             Выберите {} в браузере — скрипт продолжит автоматически.",
            account.login.as_str(),
            account.login.as_str()
        );
        let login_for_cb = account.login.to_string();
        let still = move |xml: &str| -> bool {
            let lowered = xml.to_lowercase();
            let target_lower = login_for_cb.to_lowercase();
            let wrong = !detect_other_google_emails(xml, &login_for_cb).is_empty();
            (wrong && !lowered.contains(&target_lower))
                || (!lowered.contains(&target_lower)
                    && find_action_button(xml, &["Войти", "Sign in"]).is_some())
        };
        let params = CheckpointParams {
            device_id: ctx.device_id,
            account_login: &account.login,
            reason: "browser_account",
            code: ACCOUNT_MISMATCH,
            human_message: &message,
            auth_route: "browser",
            screen_h: ctx.screen_h,
            base_dir: ctx.base_dir,
            timeout: effective_checkpoint_timeout(ctx.checkpoint_timeout),
        };
        match wait_for_human_checkpoint(device, env, &params, cancelled, &still)? {
            CheckpointOutcome::Cancelled => return Ok(false),
            CheckpointOutcome::SignedIn | CheckpointOutcome::Resumed(_) => {}
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn perform_google_sign_in(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    account: &AccountCredentials,
    totp_secret: Option<&str>,
    ctx: &AuthContext<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool, &'static str> {
    if account.login.is_empty() {
        return Ok(true);
    }
    let (screen_w, screen_h) = screen_dimensions(device);
    let ctx = AuthContext {
        screen_w,
        screen_h,
        ..*ctx
    };

    let existing_accounts = get_google_accounts(device);
    if has_google_account(&existing_accounts, &account.login) {
        return ensure_browser_google_account(device, env, account, totp_secret, &ctx, cancelled);
    }
    if !existing_accounts.is_empty() {
        env.notify(&format!(
            "⚠️ [{}] На телефоне уже есть другие Google-аккаунты: {}. Добавляю целевой {}.",
            ctx.device_id,
            existing_accounts.join(", "),
            account.login.as_str()
        ));
    }

    open_google_auth_entry(device, ctx.auth_route)?;
    if !safe_sleep(env, 3.5, cancelled) {
        return Ok(false);
    }
    if ctx.auth_route != "android_settings" {
        handle_chrome_first_run(device, env, cancelled)?;
    }

    // Ждём прогрузки экрана входа (пропускаем спиннер "Проверка..." / пустой WebView / PIN-блокировку)
    let mut xml_email = wait_and_dump_ui(device, env, cancelled, 20.0, screen_h);
    if contains_any(&xml_lower(&xml_email), LOCK_SCREEN_KEYWORDS) {
        let message = format!(
            "Телефон запросил PIN/разблокировку для добавления {}. \
             Разблокируйте телефон — сценарий автоматически продолжит вход.",
            account.login.as_str()
        );
        let timeout = effective_checkpoint_timeout(ctx.checkpoint_timeout).min(120.0);
        let params = CheckpointParams {
            device_id: ctx.device_id,
            account_login: &account.login,
            reason: "lock_screen",
            code: AUTH_NOT_CONFIRMED,
            human_message: &message,
            auth_route: ctx.auth_route,
            screen_h,
            base_dir: ctx.base_dir,
            timeout,
        };
        let is_lock = |x: &str| contains_any(&xml_lower(x), LOCK_SCREEN_KEYWORDS);
        match wait_for_human_checkpoint(device, env, &params, cancelled, &is_lock)? {
            CheckpointOutcome::Cancelled => return Ok(false),
            CheckpointOutcome::SignedIn => return Ok(true),
            CheckpointOutcome::Resumed(xml) => xml_email = xml,
        }
    }

    // Если Chrome/Google показал выбор аккаунта — выбираем "Добавить аккаунт" / целевой аккаунт
    let use_another = find_action_button(
        &xml_email,
        &[
            "Use another account",
            "Добавить аккаунт",
            "Сменить аккаунт",
            account.login.as_str(),
        ],
    );
    if let Some((x, y)) = use_another {
        if extract_content_edit_texts(&xml_email, screen_h).is_empty() {
            device.input_tap(x, y)?;
            if !safe_sleep(env, 2.5, cancelled) {
                return Ok(false);
            }
            xml_email = wait_and_dump_ui(device, env, cancelled, 15.0, screen_h);
        }
    }

    if !is_auth_foreground_inner(device, ctx.auth_route) {
        open_google_auth_entry(device, ctx.auth_route)?;
        if !safe_sleep(env, 3.5, cancelled) {
            return Ok(false);
        }
        xml_email = wait_and_dump_ui(device, env, cancelled, 15.0, screen_h);
        if !is_auth_foreground_inner(device, ctx.auth_route) {
            return Err(AUTH_NOT_CONFIRMED);
        }
    }

    // --- Этап 1: Ввод Email ---
    tap_input_field(device, env, &xml_email, screen_w, screen_h, 0.42, cancelled)?;
    if !safe_sleep(env, 0.6, cancelled) {
        return Ok(false);
    }
    device.input_text(&account.login)?;
    if !safe_sleep(env, 0.6, cancelled) {
        return Ok(false);
    }

    let next_btn = find_action_button(&xml_email, &["Далее", "Next", "Продолжить", "Continue"]);
    if let Some((nx, ny)) = next_btn {
        if u64::from(ny) >= u64::from(screen_h) * 65 / 100 && is_keyboard_active(device) {
            device.input_key(4)?;
            if !safe_sleep(env, 0.4, cancelled) {
                return Ok(false);
            }
        }
        device.input_tap(nx, ny)?;
    } else {
        device.input_key(66)?;
    }
    if !safe_sleep(env, 3.5, cancelled) {
        return Ok(false);
    }

    // --- Этап 2: Ввод пароля (с паузой при капче и продолжением со следующего экрана) ---
    let mut xml_pending = String::new();
    if !account.password.is_empty() {
        let mut xml_pass = wait_and_dump_ui(device, env, cancelled, 18.0, screen_h);
        if is_challenge_screen(&xml_pass) {
            let message = format!(
                "Появилась капча/проверка для {}. \
                 Пройдите её на телефоне и нажмите «Далее» — вход продолжится с этого места.",
                account.login.as_str()
            );
            let params = CheckpointParams {
                device_id: ctx.device_id,
                account_login: &account.login,
                reason: "challenge",
                code: AUTH_CHALLENGE_REQUIRED,
                human_message: &message,
                auth_route: ctx.auth_route,
                screen_h,
                base_dir: ctx.base_dir,
                timeout: effective_checkpoint_timeout(ctx.checkpoint_timeout),
            };
            match wait_for_human_checkpoint(device, env, &params, cancelled, &is_challenge_screen)?
            {
                CheckpointOutcome::Cancelled => return Ok(false),
                CheckpointOutcome::SignedIn => return Ok(true),
                CheckpointOutcome::Resumed(xml) => xml_pass = xml,
            }
        }
        let lowered_pass = xml_lower(&xml_pass);
        let has_password_prompt = contains_any(&lowered_pass, PASSWORD_KEYWORDS)
            || (!extract_content_edit_texts(&xml_pass, screen_h).is_empty()
                && !contains_any(&lowered_pass, TWO_FA_KEYWORDS));
        if has_password_prompt {
            if !is_auth_foreground_inner(device, ctx.auth_route) {
                env.notify(&format!(
                    "⚠️ [{}] Фокус ушёл с экрана входа Google до ввода пароля {}.",
                    ctx.device_id,
                    account.login.as_str()
                ));
                return Err(AUTH_NOT_CONFIRMED);
            }
            tap_input_field(device, env, &xml_pass, screen_w, screen_h, 0.42, cancelled)?;
            if !safe_sleep(env, 0.6, cancelled) {
                return Ok(false);
            }
            device.input_text(&account.password)?;
            if !safe_sleep(env, 0.6, cancelled) {
                return Ok(false);
            }
            let pass_btn = find_action_button(
                &xml_pass,
                &["Далее", "Next", "Войти", "Sign in", "Продолжить"],
            );
            if let Some((px, py)) = pass_btn {
                if u64::from(py) >= u64::from(screen_h) * 65 / 100 && is_keyboard_active(device) {
                    device.input_key(4)?;
                    if !safe_sleep(env, 0.4, cancelled) {
                        return Ok(false);
                    }
                }
                device.input_tap(px, py)?;
            } else {
                device.input_key(66)?;
            }
            if !safe_sleep(env, 4.0, cancelled) {
                return Ok(false);
            }
        } else {
            xml_pending = xml_pass;
        }
    }

    // --- Этап 3–4: 2FA (TOTP или пауза), доп. капча/проверки и соглашения Google ---
    for step_idx in 0..4 {
        if cancelled() {
            return Ok(false);
        }
        let xml_cur = if step_idx == 0 && !xml_pending.is_empty() {
            std::mem::take(&mut xml_pending)
        } else {
            xml_pending.clear();
            wait_and_dump_ui(device, env, cancelled, 15.0, screen_h)
        };
        if contains_any(&xml_lower(&xml_cur), TWO_FA_KEYWORDS) {
            if let Some(secret) = totp_secret {
                let code = generate_totp_code(secret, None, 30).map_err(|_| PROBE_FAILED)?;
                tap_input_field(device, env, &xml_cur, screen_w, screen_h, 0.42, cancelled)?;
                if !safe_sleep(env, 0.5, cancelled) {
                    return Ok(false);
                }
                device.input_text(&code)?;
                if !safe_sleep(env, 0.5, cancelled) {
                    return Ok(false);
                }
                let btn_2fa =
                    find_action_button(&xml_cur, &["Далее", "Next", "Подтвердить", "Verify"]);
                if let Some((bx, by)) = btn_2fa {
                    if u64::from(by) >= u64::from(screen_h) * 65 / 100 && is_keyboard_active(device)
                    {
                        device.input_key(4)?;
                        if !safe_sleep(env, 0.4, cancelled) {
                            return Ok(false);
                        }
                    }
                    device.input_tap(bx, by)?;
                } else {
                    device.input_key(66)?;
                }
                if !safe_sleep(env, 4.0, cancelled) {
                    return Ok(false);
                }
                continue;
            }
            let message = format!(
                "Запрошен код 2FA для {} (ключ в Хранилище не указан). \
                 Подтвердите вход на телефоне — скрипт автоматически продолжит.",
                account.login.as_str()
            );
            let params = CheckpointParams {
                device_id: ctx.device_id,
                account_login: &account.login,
                reason: "2fa",
                code: AUTH_2FA_REQUIRED,
                human_message: &message,
                auth_route: ctx.auth_route,
                screen_h,
                base_dir: ctx.base_dir,
                timeout: effective_checkpoint_timeout(ctx.checkpoint_timeout),
            };
            let is_2fa = |x: &str| contains_any(&xml_lower(x), TWO_FA_KEYWORDS);
            match wait_for_human_checkpoint(device, env, &params, cancelled, &is_2fa)? {
                CheckpointOutcome::Cancelled => return Ok(false),
                CheckpointOutcome::SignedIn => return Ok(true),
                CheckpointOutcome::Resumed(xml) => {
                    xml_pending = xml;
                    continue;
                }
            }
        }
        if is_challenge_screen(&xml_cur) {
            let message = format!(
                "Google запросил капчу/проверку телефона для {}. \
                 Пройдите проверку на телефоне — сценарий продолжит с этого места.",
                account.login.as_str()
            );
            let params = CheckpointParams {
                device_id: ctx.device_id,
                account_login: &account.login,
                reason: "challenge",
                code: AUTH_CHALLENGE_REQUIRED,
                human_message: &message,
                auth_route: ctx.auth_route,
                screen_h,
                base_dir: ctx.base_dir,
                timeout: effective_checkpoint_timeout(ctx.checkpoint_timeout),
            };
            match wait_for_human_checkpoint(device, env, &params, cancelled, &is_challenge_screen)?
            {
                CheckpointOutcome::Cancelled => return Ok(false),
                CheckpointOutcome::SignedIn => return Ok(true),
                CheckpointOutcome::Resumed(xml) => {
                    xml_pending = xml;
                    continue;
                }
            }
        }
        if let Some((cx, cy)) = find_action_button(&xml_cur, CONSENT_BUTTONS) {
            device.input_tap(cx, cy)?;
            if !safe_sleep(env, 2.5, cancelled) {
                return Ok(false);
            }
            continue;
        }
        break;
    }

    // --- Этап 5: Строгая проверка, что целевой аккаунт действительно вошёл в систему и в Chrome ---
    if ctx.auth_route == "android_settings" {
        let final_accounts = get_google_accounts(device);
        if !has_google_account(&final_accounts, &account.login) {
            let list = if final_accounts.is_empty() {
                "нет".to_owned()
            } else {
                final_accounts.join(", ")
            };
            env.notify(&format!(
                "🚨 [{}] Не удалось подтвердить вход в Google-аккаунт {} (текущие аккаунты на телефоне: {list}).",
                ctx.device_id, account.login.as_str()
            ));
            return Err(AUTH_NOT_CONFIRMED);
        }
    }
    ensure_browser_google_account(device, env, account, totp_secret, &ctx, cancelled)
}

// ---------------------------------------------------------------------------
// Многодневный прогрев: контроль IP/аккаунта и фазы активности.
// ---------------------------------------------------------------------------

struct WarmupParams<'a> {
    device_id: &'a str,
    account_entry_id: &'a str,
    profile: &'static RegionProfile,
    days_goal: u32,
    current_day: u32,
    rule: crate::google_warmup_store::DayWarmupRule,
    auth_route: &'a str,
    strict_env: bool,
    tg_notify: bool,
    minutes_goal: f64,
    browser_pkg: Option<&'a str>,
    base_dir: &'a Path,
    checkpoint_timeout: Option<f64>,
    run_mode: &'a str,
}

fn guard_ip_and_account(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    params: &WarmupParams<'_>,
    account: &AccountCredentials,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), &'static str> {
    // 8.1 Контроль IP (с ситуативной паузой на восстановление при сбое)
    let mut ip_ok = false;
    let mut last_network_err = NETWORK_COUNTRY_MISMATCH;
    for attempt in 0..4 {
        if cancelled() {
            return Ok(());
        }
        match device.check_network(params.profile.code, 30) {
            Ok(()) => {
                ip_ok = true;
                if attempt > 0 && last_network_err == NETWORK_COUNTRY_MISMATCH {
                    env.notify(&format!(
                        "✅ [{}] IP ({}) восстановлен, продолжаю прогрев.",
                        params.device_id, params.profile.code
                    ));
                }
                break;
            }
            Err(code) => {
                if is_critical_error(code) {
                    if code == "VPN_OFF" {
                        env.notify(&format!(
                            "🛑 [{}] Прогрев ({}) остановлен: VPN (V2Box) выключен (VPN_OFF).",
                            params.device_id, params.profile.code
                        ));
                    }
                    return Err(code);
                }
                last_network_err = code;
                if attempt == 0 && code == NETWORK_COUNTRY_MISMATCH {
                    env.notify(&format!(
                        "⚠️ [{}] Смена IP во время прогрева ({}): страна IP не совпадает. \
                         Ставлю на паузу 15 сек и жду восстановления...",
                        params.device_id, params.profile.code
                    ));
                }
                if !safe_sleep(env, 15.0, cancelled) {
                    return Ok(());
                }
            }
        }
    }
    if !ip_ok {
        let detail = match last_network_err {
            NETWORK_COUNTRY_MISMATCH => "страна IP не восстановилась",
            "IP_PROBE_EMPTY" => "сервисы проверки IP не вернули ответ",
            _ => "не удалось подтвердить внешний IP",
        };
        env.notify(&format!(
            "🛑 [{}] Прогрев ({}) остановлен: {detail} ({last_network_err}).",
            params.device_id, params.profile.code
        ));
        return Err(last_network_err);
    }

    // 8.2 Контроль активного аккаунта (не пускаем в левый аккаунт)
    if params.auth_route == "android_settings" {
        let sys_accounts = get_google_accounts(device);
        if !has_google_account(&sys_accounts, &account.login) {
            env.notify(&format!(
                "🚨 [{}] Целевой аккаунт {} пропал с устройства!",
                params.device_id,
                account.login.as_str()
            ));
            return Err(ACCOUNT_MISMATCH);
        }
    }
    let xml_now = robust_dump_ui(device, env, cancelled);
    let target_norm = account.login.trim().to_lowercase();
    if let Some(active_badge) = extract_active_account_email(&xml_now) {
        if active_badge.to_lowercase() != target_norm {
            env.notify(&format!(
                "🚨 [{}] В бейдже активен чужой аккаунт ({active_badge}) вместо {}. Останавливаю прогрев.",
                params.device_id,
                account.login.as_str()
            ));
            return Err(ACCOUNT_MISMATCH);
        }
        return Ok(());
    }
    let lowered_now = xml_lower(&xml_now);
    if GOOGLE_ACCOUNT_SCREEN_MARKERS
        .iter()
        .any(|m| lowered_now.contains(m))
    {
        let wrong_emails = detect_other_google_emails(&xml_now, &account.login);
        if !wrong_emails.is_empty() && !lowered_now.contains(&target_norm) {
            env.notify(&format!(
                "🚨 [{}] Обнаружен чужой аккаунт ({}) вместо {}. Останавливаю прогрев.",
                params.device_id,
                wrong_emails.join(", "),
                account.login.as_str()
            ));
            return Err(ACCOUNT_MISMATCH);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn check_age_gate(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    params: &WarmupParams<'_>,
    account: &AccountCredentials,
    context_label: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool, &'static str> {
    let xml_gate = dump_ui(device);
    if !is_age_verification_screen(&xml_gate) {
        return Ok(true);
    }
    let message = format!(
        "Google/YouTube ({}) запросил подтверждение возраста 18+ при {context_label} \
         для {}. Пройдите проверку (карта/ID/селфи) — сценарий продолжит.",
        params.profile.code,
        account.login.as_str()
    );
    let cp = CheckpointParams {
        device_id: params.device_id,
        account_login: &account.login,
        reason: "age_verification",
        code: AGE_VERIFICATION_REQUIRED,
        human_message: &message,
        auth_route: params.auth_route,
        screen_h: screen_dimensions(device).1,
        base_dir: params.base_dir,
        timeout: effective_checkpoint_timeout(params.checkpoint_timeout),
    };
    match wait_for_human_checkpoint(device, env, &cp, cancelled, &is_age_verification_screen)? {
        CheckpointOutcome::Cancelled => Ok(false),
        CheckpointOutcome::SignedIn | CheckpointOutcome::Resumed(_) => Ok(true),
    }
}

/// Проверяет регион Google-аккаунта на `policies.google.com/country-association-form`
/// строго через `AccountChooser` (без хардкода `/u/1/`), сохраняет в `PlanStore`.
#[allow(clippy::too_many_arguments)]
fn check_google_account_region(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    device_id: &str,
    account_entry_id: &str,
    account_login: &str,
    target_region: &str,
    browser_pkg: Option<&str>,
    plan_store: &PlanStore,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<(String, String)>, &'static str> {
    if cancelled() || account_login.trim().is_empty() {
        return Ok(None);
    }
    let chooser_url = country_association_chooser_url(account_login);
    device.open_url(&chooser_url, browser_pkg)?;
    if !safe_sleep(env, 3.5, cancelled) {
        return Ok(None);
    }
    let (_, screen_h) = screen_dimensions(device);
    let mut xml = wait_and_dump_ui(device, env, cancelled, 12.0, screen_h);
    let lowered_init = xml_lower(&xml);
    if contains_any(&lowered_init, EU_CONSENT_SCREEN_KEYWORDS)
        || contains_any(&lowered_init, DMA_LINK_SCREEN_KEYWORDS)
    {
        let _ = dismiss_eu_consent_or_dma_checked(device, env, cancelled, 3)?;
        xml = wait_and_dump_ui(device, env, cancelled, 12.0, screen_h);
    }
    // Only tap account_login on an actual account-chooser screen; never tap the
    // Google Account avatar badge when country-association-form is already open.
    if parse_country_association(&xml).is_none()
        && contains_any(&xml_lower(&xml), GOOGLE_ACCOUNT_SCREEN_MARKERS)
    {
        if let Some((px, py)) = find_action_button(&xml, &[account_login]) {
            device.input_tap(px, py)?;
            if !safe_sleep(env, 3.0, cancelled) {
                return Ok(None);
            }
            xml = wait_and_dump_ui(device, env, cancelled, 12.0, screen_h);
            let lowered_after = xml_lower(&xml);
            if contains_any(&lowered_after, EU_CONSENT_SCREEN_KEYWORDS)
                || contains_any(&lowered_after, DMA_LINK_SCREEN_KEYWORDS)
            {
                let _ = dismiss_eu_consent_or_dma_checked(device, env, cancelled, 3)?;
                xml = wait_and_dump_ui(device, env, cancelled, 12.0, screen_h);
            }
        }
    }
    if xml.trim().is_empty() {
        let _ = plan_store.record_region_check(
            account_entry_id,
            "",
            "",
            "unknown",
            "Пустой ответ страницы региона",
            false,
            None,
        );
        return Ok(None);
    }
    if let Some(active) = extract_active_account_email(&xml) {
        if active.to_lowercase() != account_login.trim().to_lowercase() {
            let _ = plan_store.record_region_check(
                account_entry_id,
                "",
                "",
                "unknown",
                &format!("Открыт другой аккаунт ({active})"),
                false,
                None,
            );
            return Ok(None);
        }
    }
    let parsed = parse_country_association(&xml);
    let (code, label, state) = match parsed {
        Some((cc, lbl)) => {
            let st = if cc.eq_ignore_ascii_case(target_region.trim()) {
                "ok"
            } else {
                "mismatch"
            };
            (cc.to_owned(), lbl, st)
        }
        None => (String::new(), String::new(), "unknown"),
    };
    if let Ok(Some((_updated, prev_code))) =
        plan_store.record_region_check(account_entry_id, &code, &label, state, "", false, None)
    {
        if !code.is_empty() && !prev_code.eq_ignore_ascii_case(&code) {
            if state == "ok" {
                env.notify(&format!(
                    "🎉 [{device_id}] Регион аккаунта {account_login} подтверждён: {code}!"
                ));
            } else {
                let from = if prev_code.is_empty() {
                    "неизвестен".to_owned()
                } else {
                    prev_code
                };
                env.notify(&format!(
                    "🌍 [{device_id}] Регион аккаунта {account_login} ({target_region}): {from} → {code}."
                ));
            }
        }
    }
    if code.is_empty() {
        Ok(None)
    } else {
        Ok(Some((code, label)))
    }
}

/// По окончании срока прогрева подаёт заявку на смену региона Google, если он не совпал.
#[allow(clippy::too_many_arguments)]
fn submit_country_association_appeal(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    device_id: &str,
    account_entry_id: &str,
    account_login: &str,
    target_region: &str,
    auth_route: &str,
    browser_pkg: Option<&str>,
    base_dir: &Path,
    checkpoint_timeout: Option<f64>,
    plan_store: &PlanStore,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool, &'static str> {
    if cancelled() {
        return Ok(false);
    }
    if let Ok(Some(plan)) = plan_store.get(account_entry_id) {
        if plan.region_status.matches_target
            && plan
                .region_status
                .detected_code
                .eq_ignore_ascii_case(target_region)
        {
            return Ok(true);
        }
        if !plan.region_status.appeal_submitted_at.trim().is_empty() {
            if let Ok(ts) =
                chrono::DateTime::parse_from_rfc3339(&plan.region_status.appeal_submitted_at)
            {
                let days = chrono::Utc::now()
                    .signed_duration_since(ts.with_timezone(&chrono::Utc))
                    .num_days();
                if days < 14 {
                    return Ok(false);
                }
            }
        }
    }
    let chooser_url = country_association_chooser_url(account_login);
    device.open_url(&chooser_url, browser_pkg)?;
    if !safe_sleep(env, 3.5, cancelled) {
        return Ok(false);
    }
    let (_, screen_h) = screen_dimensions(device);
    let mut xml = wait_and_dump_ui(device, env, cancelled, 12.0, screen_h);
    let lowered_init = xml_lower(&xml);
    if contains_any(&lowered_init, EU_CONSENT_SCREEN_KEYWORDS)
        || contains_any(&lowered_init, DMA_LINK_SCREEN_KEYWORDS)
    {
        let _ = dismiss_eu_consent_or_dma_checked(device, env, cancelled, 3)?;
        xml = wait_and_dump_ui(device, env, cancelled, 12.0, screen_h);
    }
    if let Some((px, py)) = find_action_button(&xml, &[account_login]) {
        device.input_tap(px, py)?;
        if !safe_sleep(env, 3.0, cancelled) {
            return Ok(false);
        }
        xml = wait_and_dump_ui(device, env, cancelled, 12.0, screen_h);
    }
    if is_challenge_screen(&xml) {
        let msg = format!(
            "На форме смены региона Google ({target_region}) для {account_login} появилась капча/проверка. Пройдите её на телефоне."
        );
        let cp = CheckpointParams {
            device_id,
            account_login,
            reason: "region_appeal",
            code: AUTH_CHALLENGE_REQUIRED,
            human_message: &msg,
            auth_route,
            screen_h,
            base_dir,
            timeout: effective_checkpoint_timeout(checkpoint_timeout),
        };
        match wait_for_human_checkpoint(device, env, &cp, cancelled, &is_challenge_screen)? {
            CheckpointOutcome::Cancelled => return Ok(false),
            CheckpointOutcome::SignedIn => return Ok(true),
            CheckpointOutcome::Resumed(resumed_xml) => {
                xml = resumed_xml;
            }
        }
    }
    let target_names = localized_country_names(target_region);
    if !target_names.is_empty() {
        if let Some((tx, ty)) = find_action_button(&xml, target_names) {
            device.input_tap(tx, ty)?;
            if !safe_sleep(env, 1.2, cancelled) {
                return Ok(false);
            }
            xml = robust_dump_ui(device, env, cancelled);
        }
    }
    if let Some((rx, ry)) = find_action_button(&xml, APPEAL_REASON_BUTTONS) {
        device.input_tap(rx, ry)?;
        if !safe_sleep(env, 1.2, cancelled) {
            return Ok(false);
        }
        xml = robust_dump_ui(device, env, cancelled);
    }
    let fields = extract_content_edit_texts(&xml, screen_h);
    if let Some((fx, fy)) = fields.first() {
        device.input_tap(*fx, *fy)?;
        let _ = safe_sleep(env, 0.5, cancelled);
        let country_en = target_names.first().copied().unwrap_or(target_region);
        let note = format!(
            "I permanently live in {country_en} and use my Google account from this country."
        );
        let _ = device.input_text(&note);
        let _ = safe_sleep(env, 0.6, cancelled);
        let _ = device.input_key(4);
        let _ = safe_sleep(env, 0.5, cancelled);
        xml = robust_dump_ui(device, env, cancelled);
    }
    let current = plan_store
        .get(account_entry_id)
        .ok()
        .flatten()
        .map(|p| p.region_status)
        .unwrap_or_default();
    if let Some((sx, sy)) = find_action_button(&xml, APPEAL_SUBMIT_BUTTONS) {
        device.input_tap(sx, sy)?;
        if !safe_sleep(env, 3.0, cancelled) {
            return Ok(false);
        }
        let xml_after = wait_and_dump_ui(device, env, cancelled, 12.0, screen_h);
        if is_appeal_confirmation_screen(&xml_after) {
            let _ = plan_store.record_region_check(
                account_entry_id,
                &current.detected_code,
                &current.detected_label,
                "appeal_submitted",
                &format!("Заявка на смену региона → {target_region} отправлена"),
                true,
                None,
            );
            env.notify(&format!(
                "📨 [{device_id}] Заявка на смену региона Google ({target_region}) для {account_login} отправлена!"
            ));
            return Ok(true);
        }
    }
    let _ = plan_store.record_region_check(
        account_entry_id,
        &current.detected_code,
        &current.detected_label,
        "appeal_failed",
        "Форма смены региона не подтвердила отправку — проверьте вручную",
        false,
        None,
    );
    env.notify(&format!(
        "⚠️ [{device_id}] Не удалось автоматически отправить заявку на смену региона ({target_region}) для {account_login}. Проверьте country-association-form вручную."
    ));
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn perform_heavy_day_warmup(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    params: &WarmupParams<'_>,
    account: &AccountCredentials,
    plan_store: &PlanStore,
    already_completed: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool, &'static str> {
    let profile = params.profile;
    ensure_screen_awake(device, env, cancelled)?;
    let _ = dismiss_anr_if_present(device, env, cancelled)?;
    // Run reusable in-process helper tools safely inside the same USB session:
    // never blocks or aborts the warmup on non-fatal helper warnings.
    struct WarmupToolHost<'a> {
        device: &'a dyn WarmupDevice,
        cancelled: &'a dyn Fn() -> bool,
    }
    impl crate::script_tools::ToolHost for WarmupToolHost<'_> {
        fn shell(&self, cmd: &str, timeout_secs: u64) -> Result<String, &'static str> {
            self.device.shell(cmd, timeout_secs)
        }
        fn package_installed(&self, package: &str) -> Result<bool, &'static str> {
            self.device.package_installed(package)
        }
        fn cancelled(&self) -> bool {
            (self.cancelled)()
        }
    }
    let tool_host = WarmupToolHost { device, cancelled };
    let tool_ctx = crate::script_tools::ToolContext::new();
    let health = crate::script_tools::preflight_health(&tool_host, tool_ctx)?;
    if health.status == crate::script_tools::ToolStatus::Warning {
        let _ = plan_store.set_activity(
            params.account_entry_id,
            &health.summary,
            None,
            Some("tool"),
            Some(&health.summary),
        );
        // Self-heal low storage safely (trims caches/stale UI dumps, keeps logins/data).
        if health.warnings.iter().any(|w| w.contains("мало места")) {
            let clean = crate::script_tools::storage_janitor(&tool_host, tool_ctx)?;
            let _ = plan_store.set_activity(
                params.account_entry_id,
                &clean.summary,
                None,
                Some("tool"),
                Some(&clean.summary),
            );
        }
    }
    let (screen_w, screen_h) = screen_dimensions(device);
    let session_deadline = env.now_secs() + params.minutes_goal * 60.0;

    let existing_plan = plan_store.get(params.account_entry_id).ok().flatten();
    let used_topics: Vec<String> = existing_plan
        .as_ref()
        .map(|p| p.used_topics.clone())
        .unwrap_or_default();
    let now_utc = chrono::Utc::now();
    let today_str = crate::google_warmup_store::region_today_str(profile.timezone, now_utc);
    let needs_daily_region_check = existing_plan.as_ref().is_none_or(|p| {
        if p.region_status.checked_date != today_str {
            return true;
        }
        if !p.region_status.detected_code.is_empty() {
            return false;
        }
        // Retry failed/unknown reads at most once per hour instead of locking out all day.
        crate::google_warmup_store::timestamp_rfc3339_utc(&p.region_status.checked_at)
            .is_none_or(|checked| now_utc - checked >= chrono::Duration::hours(1))
    });
    if needs_daily_region_check && !cancelled() {
        let _ = plan_store.set_activity(
            params.account_entry_id,
            &format!("Проверка региона {}", profile.code),
            None,
            None,
            None,
        );
        let _ = check_google_account_region(
            device,
            env,
            params.device_id,
            params.account_entry_id,
            &account.login,
            profile.code,
            params.browser_pkg,
            plan_store,
            cancelled,
        );
    }

    let mut topics: Vec<&str> = profile
        .search_topics
        .iter()
        .copied()
        .filter(|t| !used_topics.iter().any(|u| u == t))
        .collect();
    if topics.is_empty() {
        topics = profile.search_topics.to_vec();
    }
    shuffle(&mut topics);
    let mut topic_idx = 0usize;
    let mut yt_topics: Vec<&str> = {
        let source = if profile.youtube_topics.is_empty() {
            profile.search_topics
        } else {
            profile.youtube_topics
        };
        let fresh: Vec<&str> = source
            .iter()
            .copied()
            .filter(|t| !used_topics.iter().any(|u| u == t))
            .collect();
        if fresh.is_empty() {
            source.to_vec()
        } else {
            fresh
        }
    };
    shuffle(&mut yt_topics);
    let mut yt_idx = 0usize;
    let mut maps_list: Vec<&str> = if profile.maps_queries.is_empty() {
        vec![profile.maps_query]
    } else {
        profile.maps_queries.to_vec()
    };
    shuffle(&mut maps_list);
    let mut maps_idx = 0usize;
    let mut used_this_session: Vec<String> = Vec::new();

    loop {
        if cancelled() {
            return Ok(false);
        }
        guard_ip_and_account(device, env, params, account, cancelled)?;
        if cancelled() {
            return Ok(false);
        }

        // Фаза А: Взрослый поиск в Google (финансы/налоги/экономика/недвижимость) + чтение сайта
        let query = topics[topic_idx % topics.len()];
        topic_idx += 1;
        used_this_session.push(query.to_owned());
        let _ = plan_store.set_activity(
            params.account_entry_id,
            &format!("Поиск Google · {query}"),
            None,
            None,
            None,
        );
        let search_url = format!(
            "https://www.google.com/search?hl={}&gl={}&q={}",
            profile.hl,
            profile.gl,
            url_encode_query(query)
        );
        device.open_url(&search_url, params.browser_pkg)?;
        if !safe_sleep(env, rand_f64(3.0, 5.0), cancelled) {
            return Ok(false);
        }
        let _ = dismiss_eu_consent_or_dma_checked(device, env, cancelled, 3)?;
        if !check_age_gate(device, env, params, account, "поиске Google", cancelled)? {
            return Ok(false);
        }

        for _ in 0..2 {
            if cancelled() {
                return Ok(false);
            }
            let sx = rand_range(
                (f64::from(screen_w) * 0.4) as u32,
                (f64::from(screen_w) * 0.65) as u32,
            );
            let sy = rand_range(
                (f64::from(screen_h) * 0.72) as u32,
                (f64::from(screen_h) * 0.85) as u32,
            );
            let ey = rand_range(
                (f64::from(screen_h) * 0.28) as u32,
                (f64::from(screen_h) * 0.42) as u32,
            );
            let dx = i64::from(rand_range(0, 50)) - 25;
            let ex = (i64::from(sx) + dx).max(0) as u32;
            device.input_swipe(sx, sy, ex, ey, rand_range(300, 550))?;
            if !safe_sleep(env, rand_f64(2.5, 4.5), cancelled) {
                return Ok(false);
            }
        }

        let link_x = rand_range(
            (f64::from(screen_w) * 0.25) as u32,
            (f64::from(screen_w) * 0.68) as u32,
        );
        let link_y = rand_range(
            (f64::from(screen_h) * 0.35) as u32,
            (f64::from(screen_h) * 0.62) as u32,
        );
        device.input_tap(link_x, link_y)?;
        if !safe_sleep(env, rand_f64(4.0, 7.0), cancelled) {
            return Ok(false);
        }
        device.input_swipe(
            screen_w / 2,
            (f64::from(screen_h) * 0.75) as u32,
            screen_w / 2,
            (f64::from(screen_h) * 0.32) as u32,
            420,
        )?;
        if !safe_sleep(env, rand_f64(3.0, 6.0), cancelled) {
            return Ok(false);
        }
        device.input_key(4)?;
        if !safe_sleep(env, 1.5, cancelled) {
            return Ok(false);
        }

        // Фаза Б: Google News (начиная со 2-го дня)
        if params.rule.visit_news && env.now_secs() < session_deadline {
            let _ = plan_store.set_activity(
                params.account_entry_id,
                &format!("Google News · {}", profile.code),
                None,
                None,
                None,
            );
            let news_url = format!(
                "https://news.google.com/?hl={}&gl={}&ceid={}",
                profile.locale, profile.code, profile.ceid
            );
            device.open_url(&news_url, params.browser_pkg)?;
            if !safe_sleep(env, rand_f64(4.0, 6.5), cancelled) {
                return Ok(false);
            }
            let _ = dismiss_eu_consent_or_dma_checked(device, env, cancelled, 3)?;
            device.input_swipe(
                screen_w / 2,
                (f64::from(screen_h) * 0.75) as u32,
                screen_w / 2,
                (f64::from(screen_h) * 0.30) as u32,
                450,
            )?;
            if !safe_sleep(env, rand_f64(3.0, 5.0), cancelled) {
                return Ok(false);
            }
        }

        // Фаза В: YouTube — поиск взрослой тематики и просмотр длинного ролика (начиная с 4-го дня)
        if params.rule.visit_youtube && env.now_secs() < session_deadline {
            let yt_query = yt_topics[yt_idx % yt_topics.len()];
            yt_idx += 1;
            used_this_session.push(yt_query.to_owned());
            let _ = plan_store.set_activity(
                params.account_entry_id,
                &format!("YouTube · {yt_query}"),
                None,
                None,
                None,
            );
            let yt_search_url = format!(
                "https://www.youtube.com/results?search_query={}&hl={}&gl={}",
                url_encode_query(yt_query),
                profile.hl,
                profile.code
            );
            let has_yt = device.package_installed("com.google.android.youtube")?;
            if has_yt {
                device.open_url(&yt_search_url, Some("com.google.android.youtube"))?;
            } else {
                device.open_url(&yt_search_url, params.browser_pkg)?;
            }
            if !safe_sleep(env, rand_f64(4.0, 6.5), cancelled) {
                return Ok(false);
            }
            if has_yt {
                verify_and_switch_account_in_app_checked(
                    device,
                    env,
                    &account.login,
                    "youtube",
                    cancelled,
                )?;
            }
            let _ = dismiss_eu_consent_or_dma_checked(device, env, cancelled, 3)?;
            if !check_age_gate(device, env, params, account, "просмотре YouTube", cancelled)?
            {
                return Ok(false);
            }
            device.input_swipe(
                screen_w / 2,
                (f64::from(screen_h) * 0.72) as u32,
                screen_w / 2,
                (f64::from(screen_h) * 0.36) as u32,
                380,
            )?;
            if !safe_sleep(env, rand_f64(1.5, 2.5), cancelled) {
                return Ok(false);
            }
            let vid_x = rand_range(
                (f64::from(screen_w) * 0.30) as u32,
                (f64::from(screen_w) * 0.65) as u32,
            );
            let vid_y = rand_range(
                (f64::from(screen_h) * 0.30) as u32,
                (f64::from(screen_h) * 0.52) as u32,
            );
            device.input_tap(vid_x, vid_y)?;
            let watch_budget = (session_deadline - env.now_secs()).max(1.0);
            let watch_seconds = rand_f64(14.0, 24.0).min(watch_budget);
            if !safe_sleep(env, watch_seconds, cancelled) {
                return Ok(false);
            }
            if !check_age_gate(
                device,
                env,
                params,
                account,
                "открытии видео YouTube",
                cancelled,
            )? {
                return Ok(false);
            }
            device.input_swipe(
                screen_w / 2,
                (f64::from(screen_h) * 0.75) as u32,
                screen_w / 2,
                (f64::from(screen_h) * 0.32) as u32,
                400,
            )?;
            if !safe_sleep(env, rand_f64(2.5, 4.5), cancelled) {
                return Ok(false);
            }
        }

        // Фаза Г: Google Maps — взрослые бытовые маршруты/организации (начиная с 4-го дня)
        if params.rule.visit_maps && env.now_secs() < session_deadline {
            let maps_q = maps_list[maps_idx % maps_list.len()];
            maps_idx += 1;
            let _ = plan_store.set_activity(
                params.account_entry_id,
                "Google Maps · маршруты",
                None,
                None,
                None,
            );
            let maps_url = format!(
                "https://www.google.com/maps/search/{}/?hl={}",
                url_encode_query(&maps_q.replace('+', " ")),
                profile.hl
            );
            device.open_url(&maps_url, params.browser_pkg)?;
            if !safe_sleep(env, rand_f64(4.0, 6.5), cancelled) {
                return Ok(false);
            }
            let _ = dismiss_eu_consent_or_dma_checked(device, env, cancelled, 3)?;
            device.input_swipe(
                screen_w / 2,
                (f64::from(screen_h) * 0.68) as u32,
                screen_w / 2,
                (f64::from(screen_h) * 0.36) as u32,
                400,
            )?;
            if !safe_sleep(env, rand_f64(2.5, 4.0), cancelled) {
                return Ok(false);
            }
        }

        // Фаза Д: Gmail (начиная с 7-го дня)
        if params.rule.visit_gmail && env.now_secs() < session_deadline {
            if device.package_installed("com.google.android.gm")? {
                let _ = plan_store.set_activity(
                    params.account_entry_id,
                    "Gmail · проверка почты",
                    None,
                    None,
                    None,
                );
                device.launch_app("com.google.android.gm")?;
                if !safe_sleep(env, rand_f64(4.0, 6.5), cancelled) {
                    return Ok(false);
                }
                verify_and_switch_account_in_app_checked(
                    device,
                    env,
                    &account.login,
                    "gmail",
                    cancelled,
                )?;
                device.input_swipe(
                    screen_w / 2,
                    (f64::from(screen_h) * 0.70) as u32,
                    screen_w / 2,
                    (f64::from(screen_h) * 0.30) as u32,
                    380,
                )?;
                if !safe_sleep(env, rand_f64(2.5, 4.5), cancelled) {
                    return Ok(false);
                }
            }
        }

        // Фаза Е: Google Play витрина (начиная с 15-го дня)
        if params.rule.visit_play_store && env.now_secs() < session_deadline {
            if device.package_installed("com.android.vending")? {
                let _ = plan_store.set_activity(
                    params.account_entry_id,
                    "Google Play · витрина",
                    None,
                    None,
                    None,
                );
                device.launch_app("com.android.vending")?;
                if !safe_sleep(env, rand_f64(4.0, 6.5), cancelled) {
                    return Ok(false);
                }
                verify_and_switch_account_in_app_checked(
                    device,
                    env,
                    &account.login,
                    "play",
                    cancelled,
                )?;
                device.input_swipe(
                    screen_w / 2,
                    (f64::from(screen_h) * 0.72) as u32,
                    screen_w / 2,
                    (f64::from(screen_h) * 0.32) as u32,
                    420,
                )?;
                if !safe_sleep(env, rand_f64(2.5, 4.5), cancelled) {
                    return Ok(false);
                }
            }
        }

        if env.now_secs() >= session_deadline {
            break;
        }
    }

    let _ = plan_store.record_used_topics(params.account_entry_id, &used_this_session);
    let is_continuous = params.run_mode == "continuous";
    let (saved_plan, day_completed) = if is_continuous {
        let now_utc = chrono::Utc::now();
        let target_waves = crate::google_warmup_store::daily_target_waves(
            params.account_entry_id,
            &today_str,
            params.current_day,
            false,
        );
        let cur_waves = existing_plan
            .as_ref()
            .filter(|p| p.waves_date == today_str)
            .map_or(0, |p| p.waves_today)
            + 1;
        let will_complete_day = cur_waves >= target_waves;
        let remaining_waves = target_waves.saturating_sub(cur_waves);
        let (next_utc, is_sleep) =
            next_wave_time_utc_smart(profile, now_utc, will_complete_day, remaining_waves);
        let next_iso = next_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let wake_hhmm = format_region_time(profile, next_utc);
        let next_activity = if will_complete_day && !is_region_nighttime(profile, now_utc) {
            format!("День завершён · завтра в {wake_hhmm}")
        } else if is_sleep {
            format!("Ночной сон до {wake_hhmm}")
        } else {
            format!("Пауза отдыха до {wake_hhmm}")
        };
        let action_text = if will_complete_day {
            format!(
                "День {}/{} закрыт · волна {}/{} · {}",
                params.current_day, params.days_goal, cur_waves, target_waves, next_activity
            )
        } else {
            format!(
                "Волна {}/{} (день {}) завершена · {}",
                cur_waves, target_waves, params.current_day, next_activity
            )
        };
        plan_store
            .record_wave_progress(
                params.account_entry_id,
                params.device_id,
                profile.code,
                params.days_goal,
                params.current_day,
                params.rule.phase,
                target_waves,
                &next_iso,
                &next_activity,
                &action_text,
                params.auth_route,
                params.strict_env,
                params.tg_notify,
                Some(&today_str),
            )
            .map_err(|_| PROBE_FAILED)?
    } else {
        let p = plan_store
            .record_session(
                params.account_entry_id,
                params.device_id,
                profile.code,
                params.days_goal,
                params.current_day,
                params.rule.phase,
                already_completed,
                params.auth_route,
                params.strict_env,
                params.tg_notify,
                Some(&today_str),
            )
            .map_err(|_| PROBE_FAILED)?;
        (p, true)
    };
    let _ = day_completed;
    if saved_plan.status == "completed" {
        let final_region = check_google_account_region(
            device,
            env,
            params.device_id,
            params.account_entry_id,
            &account.login,
            profile.code,
            params.browser_pkg,
            plan_store,
            cancelled,
        )
        .ok()
        .flatten();
        let matches = final_region
            .as_ref()
            .is_some_and(|(cc, _)| cc.eq_ignore_ascii_case(profile.code));
        if !matches && !cancelled() {
            let _ = submit_country_association_appeal(
                device,
                env,
                params.device_id,
                params.account_entry_id,
                &account.login,
                profile.code,
                params.auth_route,
                params.browser_pkg,
                params.base_dir,
                params.checkpoint_timeout,
                plan_store,
                cancelled,
            );
        }
        let region_summary = match final_region {
            Some((cc, _)) if cc.eq_ignore_ascii_case(profile.code) => {
                format!("Регион Google подтверждён: {cc} ✅")
            }
            Some((cc, _)) => format!("Регион Google: {cc} (ожидался {})", profile.code),
            None => "Регион Google не удалось прочитать".to_owned(),
        };
        env.notify(&format!(
            "🏁 [{}] Прогрев Google ({}) полностью завершён: {}/{} дней! {region_summary}",
            params.device_id, profile.code, params.days_goal, params.days_goal
        ));
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// Публичная точка входа и запись шагов.
// ---------------------------------------------------------------------------

struct CheckpointGuard {
    base_dir: PathBuf,
    device_id: String,
}

impl Drop for CheckpointGuard {
    fn drop(&mut self) {
        clear_checkpoint(&self.base_dir, &self.device_id);
    }
}

struct GatedEnv<'a> {
    inner: &'a dyn WarmupEnv,
    notify_enabled: bool,
}

impl WarmupEnv for GatedEnv<'_> {
    fn load_account(&self, entry_id: &str) -> Result<AccountCredentials, &'static str> {
        self.inner.load_account(entry_id)
    }

    fn notify(&self, message: &str) {
        if self.notify_enabled {
            self.inner.notify(message);
        }
    }

    fn sleep(&self, seconds: f64, cancelled: &dyn Fn() -> bool) -> bool {
        self.inner.sleep(seconds, cancelled)
    }

    fn now_secs(&self) -> f64 {
        self.inner.now_secs()
    }
}

struct StepRecorder<'a> {
    steps: Vec<Value>,
    result: Value,
    on_step: &'a mut dyn FnMut(&Value),
    cancelled: &'a dyn Fn() -> bool,
}

impl<'a> StepRecorder<'a> {
    fn new(
        device_id: &str,
        on_step: &'a mut dyn FnMut(&Value),
        cancelled: &'a dyn Fn() -> bool,
    ) -> Self {
        Self {
            steps: Vec::new(),
            result: json!({
                "device_id": device_id,
                "route": "usb",
                "steps": [],
                "safe_retry": true,
            }),
            on_step,
            cancelled,
        }
    }

    fn mark_cancelled(&mut self, step: &'static str) {
        self.result["step"] = json!(step);
        self.result["status"] = json!("cancelled");
    }

    fn record(&mut self, step: &'static str, value_ok: bool, code: Option<&'static str>) {
        let status = if code.is_some() || !value_ok {
            "failed"
        } else {
            "succeeded"
        };
        let mut entry = json!({"id": step, "status": status});
        if let Some(code) = code {
            entry["code"] = json!(code);
        }
        (self.on_step)(&entry);
        self.steps.push(entry);
        self.result["steps"] = json!(self.steps);
        self.result["step"] = json!(step);
        self.result["status"] = json!(status);
        self.result["code"] = match code {
            Some(code) => json!(code),
            None => Value::Null,
        };
        let safe_retry = !matches!(
            code,
            Some(USB_SESSION_CHANGED) | Some(INPUT_OUTCOME_UNKNOWN)
        );
        self.result["safe_retry"] = json!(safe_retry);
        if status == "succeeded" {
            self.result["last_ok_step"] = json!(step);
        }
    }

    fn evaluate<T>(
        &mut self,
        step: &'static str,
        action: impl FnOnce() -> Result<T, &'static str>,
    ) -> Option<T> {
        if (self.cancelled)() {
            self.mark_cancelled(step);
            return None;
        }
        let outcome = action();
        if (self.cancelled)() {
            self.mark_cancelled(step);
            return None;
        }
        match outcome {
            Ok(value) => {
                self.record(step, true, None);
                Some(value)
            }
            Err(code) => {
                self.record(step, false, Some(code));
                None
            }
        }
    }

    fn evaluate_flag(
        &mut self,
        step: &'static str,
        action: impl FnOnce() -> Result<bool, &'static str>,
    ) -> bool {
        if (self.cancelled)() {
            self.mark_cancelled(step);
            return false;
        }
        let outcome = action();
        if (self.cancelled)() {
            self.mark_cancelled(step);
            return false;
        }
        match outcome {
            Ok(true) => {
                self.record(step, true, None);
                true
            }
            Ok(false) => {
                self.record(step, false, None);
                false
            }
            Err(code) => {
                self.record(step, false, Some(code));
                false
            }
        }
    }

    fn finish(self) -> Value {
        self.result
    }
}

/// Выполняет многодневный прогрев Google-аккаунта с 2FA, контролем IP и алертами в Telegram.
pub fn run(
    device_id: &str,
    options: &WarmupOptions,
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    plan_store: &PlanStore,
    cancelled: &dyn Fn() -> bool,
    on_step: &mut dyn FnMut(&Value),
) -> Value {
    if cancelled() {
        return json!({
            "device_id": device_id,
            "route": "usb",
            "status": "cancelled",
            "safe_retry": true,
        });
    }

    let clean_region = if options.region.is_empty() {
        "US".to_owned()
    } else {
        options.region.trim().to_uppercase()
    };
    let Some(profile) = region_profile(&clean_region) else {
        return json!({
            "device_id": device_id,
            "route": "usb",
            "status": "failed",
            "code": PROBE_FAILED,
            "safe_retry": true,
        });
    };
    let days_goal = options.target_days.clamp(1, 365);
    let clean_auth_route = if options.auth_route.is_empty() {
        "android_settings".to_owned()
    } else {
        options.auth_route.trim().to_lowercase()
    };
    let gated_env = GatedEnv {
        inner: env,
        notify_enabled: options.tg_notify,
    };
    let env: &dyn WarmupEnv = &gated_env;
    let base_dir = checkpoint_base_dir(plan_store);
    let _checkpoint_guard = CheckpointGuard {
        base_dir: base_dir.clone(),
        device_id: device_id.to_owned(),
    };

    let mut recorder = StepRecorder::new(device_id, on_step, cancelled);

    // 1. Проверка USB-транспорта
    if recorder
        .evaluate(STEP_TRANSPORT, || device.check_transport())
        .is_none()
    {
        return recorder.finish();
    }

    // 2. Получение аккаунта и 2FA-ключа из Хранилища
    let account = match recorder.evaluate(STEP_ACCOUNT_LOOKUP, || {
        let acc = env.load_account(&options.account_entry_id)?;
        if acc.login.trim().is_empty() {
            return Err(ACCOUNT_NOT_ASSIGNED);
        }
        Ok(acc)
    }) {
        Some(acc) => acc,
        None => return recorder.finish(),
    };

    // 3. Проверка правил многодневной отлеги (план прогрева)
    let run_mode = crate::google_warmup_store::normalize_run_mode(&options.run_mode);
    let region_today =
        crate::google_warmup_store::region_today_str(profile.timezone, chrono::Utc::now());
    let plan_info = match recorder.evaluate(STEP_PLAN_CHECK, || {
        match plan_store.prepare_session_with_mode(
            &options.account_entry_id,
            device_id,
            profile.code,
            days_goal,
            &clean_auth_route,
            options.strict_env,
            options.tg_notify,
            true,
            options.force_session,
            run_mode,
            Some(&region_today),
        ) {
            Ok(value) => Ok(value),
            Err(PlanError::Probe(code)) => Err(code),
            Err(PlanError::Store(_)) => Err(PROBE_FAILED),
        }
    }) {
        Some(info) => info,
        None => return recorder.finish(),
    };
    let (current_day, rule, already_completed) = plan_info;
    // In continuous 24/7 mode, respect nighttime in target region (23:00–08:30)
    // unless the operator explicitly forced an immediate test launch.
    if run_mode == "continuous" && !options.force_session {
        let now_utc = chrono::Utc::now();
        if is_region_nighttime(profile, now_utc) {
            let wake_utc = next_morning_utc(profile, now_utc);
            let wake_iso = wake_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let wake_hhmm = format_region_time(profile, wake_utc);
            let activity = format!("Ночной сон до {wake_hhmm}");
            let _ = plan_store.set_activity(
                &options.account_entry_id,
                &activity,
                Some(&wake_iso),
                Some("sleep"),
                Some(&format!("Автономный ночной сон до {wake_hhmm}")),
            );
            recorder.record(STEP_WARMUP, true, None);
            recorder.result["status"] = json!("succeeded");
            return recorder.finish();
        }
        let ig_peer = PlanStore::new(
            plan_store
                .path()
                .with_file_name("instagram_warmup_plans.json"),
        );
        if let Some(until) = ig_peer.peer_cooldown_until(device_id, now_utc, 180) {
            let until_iso = until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let until_hhmm = format_region_time(profile, until);
            let activity = format!("Пауза после Instagram до {until_hhmm}");
            let _ = plan_store.set_activity(
                &options.account_entry_id,
                &activity,
                Some(&until_iso),
                Some("defer"),
                Some(&format!(
                    "Отложено до {until_hhmm}: только что завершил работу Instagram"
                )),
            );
            recorder.record(STEP_WARMUP, true, None);
            recorder.result["status"] = json!("succeeded");
            return recorder.finish();
        }
    }
    let minutes_goal = match options.session_minutes {
        Some(minutes) => minutes.clamp(1, 60),
        None if run_mode == "continuous" => rule.session_minutes.clamp(6, 12),
        None => rule.session_minutes,
    };

    // 4. Начальная проверка выходного IP и страны в модуле «Сеть»
    if recorder
        .evaluate(STEP_NETWORK_PREFLIGHT, || {
            // Always perform a fresh live exit-IP check before opening any Google surface.
            // Retry once on transient TIMEOUT/NETWORK_UNVERIFIED/IP_PROBE_EMPTY (never on country mismatch or VPN_OFF).
            match device.check_network(profile.code, 0) {
                Err("TIMEOUT" | "NETWORK_UNVERIFIED" | "IP_PROBE_EMPTY") if !cancelled() => {
                    if !safe_sleep(env, 2.0, cancelled) {
                        return Err("CANCELLED");
                    }
                    device.check_network(profile.code, 0)
                }
                other => other,
            }
        })
        .is_none()
    {
        let code = recorder.result["code"].as_str().unwrap_or_default();
        if code == NETWORK_COUNTRY_MISMATCH {
            env.notify(&format!(
                "🚨 [{}] Прогрев {} не запущен: страна внешнего IP не соответствует {}.",
                device_id, profile.code, profile.code
            ));
        } else if code == "VPN_OFF" {
            env.notify(&format!(
                "🚨 [{}] Прогрев {} не запущен: VPN (V2Box) выключен (VPN_OFF).",
                device_id, profile.code
            ));
        } else if code == "IP_PROBE_EMPTY" {
            env.notify(&format!(
                "🚨 [{}] Прогрев {} не запущен: сервисы проверки IP не вернули ответ (IP_PROBE_EMPTY).",
                device_id, profile.code
            ));
        } else if !code.is_empty() {
            env.notify(&format!(
                "🚨 [{}] Прогрев {} не запущен: не удалось проверить внешний IP ({code}). Проверьте интернет и вкладку «Сеть».",
                device_id, profile.code
            ));
        }
        return recorder.finish();
    }

    // 5. Проверка и выравнивание обстановки телефона (часовой пояс + локаль + формат времени)
    let env_info = recorder.evaluate(STEP_ENV_CHECK, || {
        check_and_align_environment(device, profile, options.strict_env)
    });
    if env_info.is_none() {
        env.notify(&format!(
            "🚨 [{}] Ошибка обстановки телефона для региона {} (ENV_MISMATCH).",
            device_id, profile.code
        ));
        return recorder.finish();
    }

    // No routine start notification — Telegram is reserved for alerts, checkpoints,
    // region changes, and final completion.

    // 6. Запуск Chrome или Настроек и 7. Авторизация с подтверждением аккаунта
    let mut browser_pkg: Option<&'static str> = None;
    let launch_ok = recorder.evaluate_flag(STEP_APP_LAUNCH, || {
        let has_chrome = device.package_installed("com.android.chrome")?;
        if has_chrome {
            browser_pkg = Some("com.android.chrome");
        }
        Ok(true)
    });
    if !launch_ok {
        return recorder.finish();
    }

    let totp_secret = account.totp_secret.as_ref().map(|s| s.as_str());
    let checkpoint_timeout = options
        .human_checkpoint_timeout_secs
        .map(|secs| secs as f64);
    let auth_ctx = AuthContext {
        device_id,
        auth_route: &clean_auth_route,
        base_dir: &base_dir,
        screen_w: 0,
        screen_h: 0,
        checkpoint_timeout,
    };
    let auth_ok = recorder.evaluate_flag(STEP_AUTH, || {
        perform_google_sign_in(device, env, &account, totp_secret, &auth_ctx, cancelled)
    });
    if !auth_ok {
        return recorder.finish();
    }

    // 8. Постоянный контроль IP и активного аккаунта во время прогрева + 9. Прогрев по правилам дня
    let warmup_params = WarmupParams {
        device_id,
        account_entry_id: &options.account_entry_id,
        profile,
        days_goal,
        current_day,
        rule,
        auth_route: &clean_auth_route,
        strict_env: options.strict_env,
        tg_notify: options.tg_notify,
        minutes_goal: f64::from(minutes_goal),
        browser_pkg,
        base_dir: &base_dir,
        checkpoint_timeout,
        run_mode,
    };
    let warmup_ok = recorder.evaluate_flag(STEP_WARMUP, || {
        perform_heavy_day_warmup(
            device,
            env,
            &warmup_params,
            &account,
            plan_store,
            already_completed,
            cancelled,
        )
    });

    if cancelled() {
        recorder.result["status"] = json!("cancelled");
    } else if warmup_ok {
        recorder.result["status"] = json!("succeeded");
    } else {
        recorder.result["status"] = json!("failed");
    }
    recorder.finish()
}

/// Отдельная проверка (и при необходимости заявка на смену) региона Google-аккаунта.
pub fn run_region_check(
    device_id: &str,
    options: &WarmupOptions,
    submit_appeal_if_mismatch: bool,
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    plan_store: &PlanStore,
    cancelled: &dyn Fn() -> bool,
    on_step: &mut dyn FnMut(&Value),
) -> Value {
    if cancelled() {
        return json!({
            "device_id": device_id,
            "route": "usb",
            "status": "cancelled",
            "safe_retry": true,
        });
    }
    let clean_region = if options.region.is_empty() {
        "US".to_owned()
    } else {
        options.region.trim().to_uppercase()
    };
    let Some(profile) = region_profile(&clean_region) else {
        return json!({
            "device_id": device_id,
            "route": "usb",
            "status": "failed",
            "code": PROBE_FAILED,
            "safe_retry": true,
        });
    };
    let gated_env = GatedEnv {
        inner: env,
        notify_enabled: options.tg_notify,
    };
    let env: &dyn WarmupEnv = &gated_env;
    let base_dir = checkpoint_base_dir(plan_store);
    let _checkpoint_guard = CheckpointGuard {
        base_dir: base_dir.clone(),
        device_id: device_id.to_owned(),
    };
    let mut recorder = StepRecorder::new(device_id, on_step, cancelled);

    if recorder
        .evaluate(STEP_TRANSPORT, || device.check_transport())
        .is_none()
    {
        return recorder.finish();
    }
    let account = match recorder.evaluate(STEP_ACCOUNT_LOOKUP, || {
        let acc = env.load_account(&options.account_entry_id)?;
        if acc.login.trim().is_empty() {
            return Err(ACCOUNT_NOT_ASSIGNED);
        }
        Ok(acc)
    }) {
        Some(acc) => acc,
        None => return recorder.finish(),
    };
    let mut browser_pkg: Option<&'static str> = None;
    if !recorder.evaluate_flag(STEP_APP_LAUNCH, || {
        ensure_screen_awake(device, env, cancelled)?;
        if device.package_installed("com.android.chrome")? {
            browser_pkg = Some("com.android.chrome");
        }
        Ok(true)
    }) {
        return recorder.finish();
    }
    let checked = recorder.evaluate(STEP_REGION_CHECK, || {
        check_google_account_region(
            device,
            env,
            device_id,
            &options.account_entry_id,
            &account.login,
            profile.code,
            browser_pkg,
            plan_store,
            cancelled,
        )
    });
    let Some(region_opt) = checked else {
        return recorder.finish();
    };
    let matches = region_opt
        .as_ref()
        .is_some_and(|(cc, _)| cc.eq_ignore_ascii_case(profile.code));
    if submit_appeal_if_mismatch && !matches && !cancelled() {
        let _ = recorder.evaluate_flag(STEP_REGION_APPEAL, || {
            submit_country_association_appeal(
                device,
                env,
                device_id,
                &options.account_entry_id,
                &account.login,
                profile.code,
                &options.auth_route,
                browser_pkg,
                &base_dir,
                options.human_checkpoint_timeout_secs.map(|s| s as f64),
                plan_store,
                cancelled,
            )
        });
    }
    if cancelled() {
        recorder.result["status"] = json!("cancelled");
    } else {
        recorder.result["status"] = json!("succeeded");
    }
    recorder.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::google_warmup_store::{get_checkpoint, mark_checkpoint_resumed};
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tempfile::TempDir;
    use zeroize::Zeroizing;

    const ENTRY: &str = "0123456789abcdef0123456789abcdef";

    type DumpHandler = Box<dyn FnMut(usize) -> String>;
    type AccountsHandler = Box<dyn FnMut() -> String>;

    struct FakeDevice {
        transport_err: Option<&'static str>,
        network_results: RefCell<VecDeque<Result<(), &'static str>>>,
        network_default: Result<(), &'static str>,
        timezone: RefCell<String>,
        locale: RefCell<String>,
        time_format: RefCell<String>,
        accounts_dump: RefCell<String>,
        accounts_handler: RefCell<Option<AccountsHandler>>,
        dumpsys_window: RefCell<String>,
        dumpsys_ime: RefCell<String>,
        ui_queue: RefCell<VecDeque<String>>,
        last_ui: RefCell<String>,
        default_ui: RefCell<String>,
        dump_count: Cell<usize>,
        dump_handler: RefCell<Option<DumpHandler>>,
        screen_size: String,
        installed_chrome: bool,
        installed_yt: bool,
        installed_gmail: bool,
        installed_play: bool,
        apply_env_writes: bool,
        shell_calls: RefCell<Vec<String>>,
        actions: RefCell<Vec<String>>,
        typed_texts: RefCell<Vec<String>>,
        opened_urls: RefCell<Vec<String>>,
        env_writes: RefCell<Vec<(String, String)>>,
    }

    impl FakeDevice {
        fn new() -> Self {
            Self {
                transport_err: None,
                network_results: RefCell::new(VecDeque::new()),
                network_default: Ok(()),
                timezone: RefCell::new("America/New_York".to_owned()),
                locale: RefCell::new("en-US".to_owned()),
                time_format: RefCell::new("12".to_owned()),
                accounts_dump: RefCell::new(
                    "Account {name=user@gmail.com, type=com.google}".to_owned(),
                ),
                accounts_handler: RefCell::new(None),
                dumpsys_window: RefCell::new(
                    "mCurrentFocus=Window{com.google.android.gms}".to_owned(),
                ),
                dumpsys_ime: RefCell::new("mInputShown=false".to_owned()),
                ui_queue: RefCell::new(VecDeque::new()),
                last_ui: RefCell::new(String::new()),
                default_ui: RefCell::new(
                    r#"<hierarchy><node text="Search Google" class="android.widget.TextView" bounds="[20,100][300,160]" /></hierarchy>"#
                        .to_owned(),
                ),
                dump_count: Cell::new(0),
                dump_handler: RefCell::new(None),
                screen_size: "Physical size: 1080x2400".to_owned(),
                installed_chrome: true,
                installed_yt: true,
                installed_gmail: true,
                installed_play: true,
                apply_env_writes: true,
                shell_calls: RefCell::new(Vec::new()),
                actions: RefCell::new(Vec::new()),
                typed_texts: RefCell::new(Vec::new()),
                opened_urls: RefCell::new(Vec::new()),
                env_writes: RefCell::new(Vec::new()),
            }
        }
    }

    impl WarmupDevice for FakeDevice {
        fn check_transport(&self) -> Result<(), &'static str> {
            match self.transport_err {
                Some(code) => Err(code),
                None => Ok(()),
            }
        }

        fn shell(&self, cmd: &str, _timeout_secs: u64) -> Result<String, &'static str> {
            self.shell_calls.borrow_mut().push(cmd.to_owned());
            if cmd.contains("persist.sys.timezone") {
                return Ok(self.timezone.borrow().clone());
            }
            if cmd.contains("persist.sys.locale") || cmd.contains("system_locales") {
                return Ok(self.locale.borrow().clone());
            }
            if cmd.contains("time_12_24") {
                return Ok(self.time_format.borrow().clone());
            }
            if cmd.contains("dumpsys account") {
                if let Some(handler) = self.accounts_handler.borrow_mut().as_mut() {
                    return Ok(handler());
                }
                return Ok(self.accounts_dump.borrow().clone());
            }
            if cmd.contains("dumpsys window") {
                return Ok(self.dumpsys_window.borrow().clone());
            }
            if cmd.contains("dumpsys input_method") {
                return Ok(self.dumpsys_ime.borrow().clone());
            }
            if cmd.contains("wm size") {
                return Ok(self.screen_size.clone());
            }
            if cmd.contains("uiautomator dump") {
                let index = self.dump_count.get();
                self.dump_count.set(index + 1);
                let xml = if let Some(handler) = self.dump_handler.borrow_mut().as_mut() {
                    handler(index)
                } else {
                    self.ui_queue
                        .borrow_mut()
                        .pop_front()
                        .unwrap_or_else(|| self.default_ui.borrow().clone())
                };
                *self.last_ui.borrow_mut() = xml;
                return Ok("UI hierchary dumped to: /data/local/tmp/window_dump.xml".to_owned());
            }
            if cmd.contains("window_dump.xml") {
                return Ok(self.last_ui.borrow().clone());
            }
            Ok(String::new())
        }

        fn write_env(&self, cmd: &str, action: &str) -> Result<(), &'static str> {
            self.env_writes
                .borrow_mut()
                .push((action.to_owned(), cmd.to_owned()));
            if self.apply_env_writes {
                if cmd.contains("set-timezone") || cmd.contains("persist.sys.timezone") {
                    if let Some(tz) = cmd.split_whitespace().last() {
                        *self.timezone.borrow_mut() = tz.trim_matches('\'').to_owned();
                    }
                } else if cmd.contains("system_locales") || cmd.contains("persist.sys.locale") {
                    if let Some(loc) = cmd.split_whitespace().last() {
                        *self.locale.borrow_mut() = loc.trim_matches('\'').to_owned();
                    }
                } else if cmd.contains("time_12_24") {
                    if let Some(tf) = cmd.split_whitespace().last() {
                        *self.time_format.borrow_mut() = tf.to_owned();
                    }
                }
            }
            Ok(())
        }

        fn input_tap(&self, x: u32, y: u32) -> Result<(), &'static str> {
            self.actions.borrow_mut().push(format!("tap:{x},{y}"));
            Ok(())
        }

        fn input_swipe(
            &self,
            x1: u32,
            y1: u32,
            x2: u32,
            y2: u32,
            _duration_ms: u32,
        ) -> Result<(), &'static str> {
            self.actions
                .borrow_mut()
                .push(format!("swipe:{x1},{y1}->{x2},{y2}"));
            Ok(())
        }

        fn input_key(&self, key: u32) -> Result<(), &'static str> {
            self.actions.borrow_mut().push(format!("key:{key}"));
            Ok(())
        }

        fn input_text(&self, text: &str) -> Result<(), &'static str> {
            self.typed_texts.borrow_mut().push(text.to_owned());
            Ok(())
        }

        fn launch_app(&self, package: &str) -> Result<(), &'static str> {
            self.actions.borrow_mut().push(format!("launch:{package}"));
            Ok(())
        }

        fn open_url(&self, url: &str, _package: Option<&str>) -> Result<(), &'static str> {
            self.opened_urls.borrow_mut().push(url.to_owned());
            Ok(())
        }

        fn package_installed(&self, package: &str) -> Result<bool, &'static str> {
            Ok(match package {
                "com.android.chrome" => self.installed_chrome,
                "com.google.android.youtube" => self.installed_yt,
                "com.google.android.gm" => self.installed_gmail,
                "com.android.vending" => self.installed_play,
                _ => false,
            })
        }

        fn check_network(&self, _region: &str, _max_age_secs: i64) -> Result<(), &'static str> {
            if let Some(res) = self.network_results.borrow_mut().pop_front() {
                res
            } else {
                self.network_default
            }
        }
    }

    struct FakeEnv {
        account: Result<AccountCredentials, &'static str>,
        notifications: RefCell<Vec<String>>,
        now: Cell<f64>,
        advance_per_sleep: f64,
        on_sleep: RefCell<Option<Box<dyn FnMut(usize)>>>,
        sleep_count: Cell<usize>,
        sleep_seconds: RefCell<Vec<f64>>,
    }

    impl FakeEnv {
        fn new(login: &str, password: &str, totp: Option<&str>) -> Self {
            Self {
                account: Ok(AccountCredentials {
                    login: Zeroizing::new(login.to_owned()),
                    password: Zeroizing::new(password.to_owned()),
                    totp_secret: totp.map(|s| Zeroizing::new(s.to_owned())),
                }),
                notifications: RefCell::new(Vec::new()),
                now: Cell::new(1_700_000_000.0),
                advance_per_sleep: 0.0,
                on_sleep: RefCell::new(None),
                sleep_count: Cell::new(0),
                sleep_seconds: RefCell::new(Vec::new()),
            }
        }
    }

    impl WarmupEnv for FakeEnv {
        fn load_account(&self, _entry_id: &str) -> Result<AccountCredentials, &'static str> {
            match &self.account {
                Ok(acc) => Ok(AccountCredentials {
                    login: acc.login.clone(),
                    password: acc.password.clone(),
                    totp_secret: acc.totp_secret.clone(),
                }),
                Err(code) => Err(code),
            }
        }

        fn notify(&self, message: &str) {
            self.notifications.borrow_mut().push(message.to_owned());
        }

        fn sleep(&self, seconds: f64, cancelled: &dyn Fn() -> bool) -> bool {
            if cancelled() {
                return false;
            }
            let idx = self.sleep_count.get() + 1;
            self.sleep_count.set(idx);
            self.sleep_seconds.borrow_mut().push(seconds);
            if let Some(cb) = self.on_sleep.borrow_mut().as_mut() {
                cb(idx);
            }
            self.now
                .set(self.now.get() + seconds.max(self.advance_per_sleep));
            !cancelled()
        }

        fn now_secs(&self) -> f64 {
            self.now.get()
        }
    }

    #[test]
    fn regions_and_unknown_region_fail_before_transport() {
        assert_eq!(supported_regions().len(), 9);
        for code in supported_regions() {
            assert!(region_profile(&code.to_lowercase()).is_some());
        }
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let mut dev = FakeDevice::new();
        dev.transport_err = Some(USB_DISCONNECTED);
        let env = FakeEnv::new("user@gmail.com", "pw", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "ZZ".to_owned(),
            ..Default::default()
        };
        let mut steps = Vec::new();
        let res = run("dev1", &opts, &dev, &env, &store, &|| false, &mut |s| {
            steps.push(s.clone())
        });
        assert_eq!(res["status"], "failed");
        assert_eq!(res["code"], PROBE_FAILED);
        assert!(steps.is_empty());
    }

    #[test]
    fn google_warmup_us_checks_env_and_records_day1() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let dev = FakeDevice::new();
        *dev.timezone.borrow_mut() = "America/New_York".to_owned();
        *dev.locale.borrow_mut() = "en-US".to_owned();
        *dev.accounts_dump.borrow_mut() =
            "  Account {name=us.user@gmail.com, type=com.google}\n".to_owned();
        *dev.default_ui.borrow_mut() =
            r#"<hierarchy><node text="Account us.user@gmail.com" /></hierarchy>"#.to_owned();
        let env = FakeEnv::new("us.user@gmail.com", "secret-pass", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "US".to_owned(),
            target_days: 7,
            session_minutes: Some(1),
            strict_env: true,
            ..Default::default()
        };
        let mut steps = Vec::new();
        let res = run("DEV_US", &opts, &dev, &env, &store, &|| false, &mut |s| {
            steps.push(s.clone())
        });
        assert_eq!(res["status"], "succeeded", "res={res}");
        assert!(res.get("account").is_none());
        let plan = store.get(ENTRY).unwrap().expect("plan must be recorded");
        assert_eq!(plan.completed_days, 1);
        assert_eq!(plan.region, "US");
        let urls = dev.opened_urls.borrow();
        assert!(
            urls.iter().any(|url| url.contains("hl=en&gl=us")),
            "urls={urls:?}"
        );
        let actions: Vec<String> = steps
            .iter()
            .map(|step| step["id"].as_str().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(
            actions,
            vec![
                STEP_TRANSPORT,
                STEP_ACCOUNT_LOOKUP,
                STEP_PLAN_CHECK,
                STEP_NETWORK_PREFLIGHT,
                STEP_ENV_CHECK,
                STEP_APP_LAUNCH,
                STEP_AUTH,
                STEP_WARMUP,
            ]
        );
        let serialized = format!("{} {}", res, json!(steps));
        assert!(!serialized.contains("secret-pass"));
        assert!(dev
            .env_writes
            .borrow()
            .iter()
            .any(|(action, _)| action == "clock_set"));
    }

    #[test]
    fn strict_env_blocks_mismatched_phone_for_us_warmup() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let mut dev = FakeDevice::new();
        dev.apply_env_writes = false;
        *dev.timezone.borrow_mut() = "Europe/Moscow".to_owned();
        *dev.locale.borrow_mut() = "ru-RU".to_owned();
        *dev.accounts_dump.borrow_mut() =
            "  Account {name=us.user@gmail.com, type=com.google}\n".to_owned();
        let env = FakeEnv::new("us.user@gmail.com", "secret-pass", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "US".to_owned(),
            target_days: 7,
            session_minutes: Some(1),
            strict_env: true,
            ..Default::default()
        };
        let res = run("DEV_US", &opts, &dev, &env, &store, &|| false, &mut |_| {});
        assert_eq!(res["status"], "failed");
        assert_eq!(res["step"], STEP_ENV_CHECK);
        assert_eq!(res["code"], ENV_MISMATCH);
        assert!(dev.opened_urls.borrow().is_empty());
        let writes = dev.env_writes.borrow();
        let actions: Vec<&str> = writes.iter().map(|(action, _)| action.as_str()).collect();
        assert!(actions.contains(&"timezone_auto"));
        assert!(actions.contains(&"timezone_set"));
        assert!(actions.contains(&"locale_set"));
        assert!(actions.contains(&"clock_set"));
    }

    #[test]
    fn env_alignment_applies_timezone_locale_and_clock() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let dev = FakeDevice::new();
        *dev.timezone.borrow_mut() = "UTC".to_owned();
        *dev.locale.borrow_mut() = "ru-RU".to_owned();
        *dev.time_format.borrow_mut() = "24".to_owned();
        *dev.accounts_dump.borrow_mut() =
            "  Account {name=us.user@gmail.com, type=com.google}\n".to_owned();
        *dev.default_ui.borrow_mut() =
            r#"<hierarchy><node text="Account us.user@gmail.com" /></hierarchy>"#.to_owned();
        let env = FakeEnv::new("us.user@gmail.com", "secret-pass", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "US".to_owned(),
            session_minutes: Some(1),
            strict_env: true,
            ..Default::default()
        };
        let res = run(
            "DEV_ALIGN",
            &opts,
            &dev,
            &env,
            &store,
            &|| false,
            &mut |_| {},
        );
        assert_eq!(res["status"], "succeeded", "res={res}");
        assert_eq!(*dev.timezone.borrow(), "America/New_York");
        assert_eq!(*dev.locale.borrow(), "en-US");
        assert_eq!(*dev.time_format.borrow(), "12");
        let writes = dev.env_writes.borrow();
        let actions: Vec<&str> = writes.iter().map(|(action, _)| action.as_str()).collect();
        assert_eq!(
            actions,
            vec!["timezone_auto", "timezone_set", "locale_set", "clock_set"]
        );
    }

    #[test]
    fn network_preflight_failure_stops_before_auth() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let mut dev = FakeDevice::new();
        dev.network_default = Err(NETWORK_COUNTRY_MISMATCH);
        let env = FakeEnv::new("user@gmail.com", "pw", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "DE".to_owned(),
            session_minutes: Some(1),
            ..Default::default()
        };
        let res = run("DEV_NET", &opts, &dev, &env, &store, &|| false, &mut |_| {});
        assert_eq!(res["status"], "failed");
        assert_eq!(res["step"], STEP_NETWORK_PREFLIGHT);
        assert_eq!(res["code"], NETWORK_COUNTRY_MISMATCH);
        assert!(dev.opened_urls.borrow().is_empty());
    }

    #[test]
    fn ip_guard_recovers_after_transient_failure() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let dev = FakeDevice::new();
        *dev.accounts_dump.borrow_mut() =
            "  Account {name=us.ok@gmail.com, type=com.google}\n".to_owned();
        *dev.default_ui.borrow_mut() =
            r#"<hierarchy><node text="Account us.ok@gmail.com" /></hierarchy>"#.to_owned();
        *dev.network_results.borrow_mut() =
            VecDeque::from(vec![Ok(()), Err(NETWORK_COUNTRY_MISMATCH), Ok(())]);
        let env = FakeEnv::new("us.ok@gmail.com", "secret", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "US".to_owned(),
            session_minutes: Some(1),
            ..Default::default()
        };
        let res = run(
            "DEV_GUARD",
            &opts,
            &dev,
            &env,
            &store,
            &|| false,
            &mut |_| {},
        );
        assert_eq!(res["status"], "succeeded", "res={res}");
        let notes = env.notifications.borrow().join(" ");
        assert!(notes.contains("Смена IP"), "notes={notes}");
        assert!(notes.contains("восстановлен"), "notes={notes}");
        assert!(env
            .sleep_seconds
            .borrow()
            .iter()
            .any(|seconds| (*seconds - 15.0).abs() < 1e-9));
    }

    #[test]
    fn ip_guard_propagates_usb_disconnect_without_retry() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let dev = FakeDevice::new();
        *dev.accounts_dump.borrow_mut() =
            "  Account {name=user@gmail.com, type=com.google}\n".to_owned();
        *dev.default_ui.borrow_mut() =
            r#"<hierarchy><node text="Account user@gmail.com" /></hierarchy>"#.to_owned();
        *dev.network_results.borrow_mut() = VecDeque::from(vec![Ok(()), Err(USB_DISCONNECTED)]);
        let env = FakeEnv::new("user@gmail.com", "pw", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "US".to_owned(),
            session_minutes: Some(1),
            ..Default::default()
        };
        let res = run("DEV_USB", &opts, &dev, &env, &store, &|| false, &mut |_| {});
        assert_eq!(res["status"], "failed");
        assert_eq!(res["step"], STEP_WARMUP);
        assert_eq!(res["code"], USB_DISCONNECTED);
        assert!(!env
            .sleep_seconds
            .borrow()
            .iter()
            .any(|seconds| (*seconds - 15.0).abs() < 1e-9));
    }

    #[test]
    fn challenge_on_password_screen_times_out_to_auth_challenge_required() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let dev = FakeDevice::new();
        *dev.accounts_dump.borrow_mut() = "  Accounts: 0\n".to_owned();
        *dev.dump_handler.borrow_mut() = Some(Box::new(|idx| {
            if idx == 0 {
                r#"<hierarchy><node class="android.widget.EditText" bounds="[100,400][900,500]" /></hierarchy>"#
                    .to_owned()
            } else {
                r#"<hierarchy><node text="Type the text you hear or see CAPTCHA" /></hierarchy>"#
                    .to_owned()
            }
        }));
        let env = FakeEnv::new("cap@gmail.com", "secret", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "US".to_owned(),
            target_days: 7,
            strict_env: true,
            human_checkpoint_timeout_secs: Some(0),
            ..Default::default()
        };
        let res = run("DEV_CAP", &opts, &dev, &env, &store, &|| false, &mut |_| {});
        assert_eq!(res["status"], "failed", "res={res}");
        assert_eq!(res["step"], STEP_AUTH);
        assert_eq!(res["code"], AUTH_CHALLENGE_REQUIRED);
        assert!(get_checkpoint(dir.path(), "DEV_CAP").is_none());
        assert!(!dev.typed_texts.borrow().iter().any(|text| text == "secret"));
    }

    #[test]
    fn captcha_pause_resumes_directly_into_password_without_restarting() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let mut dev = FakeDevice::new();
        dev.screen_size = "Physical size: 720x1600".to_owned();
        let signed_in = Rc::new(Cell::new(false));
        let checkpoint_seen: Rc<RefCell<Vec<crate::google_warmup_store::WarmupCheckpoint>>> =
            Rc::new(RefCell::new(Vec::new()));
        let cp_dir = dir.path().to_path_buf();
        let dump_signed = signed_in.clone();
        let dump_seen = checkpoint_seen.clone();
        let dump_dir = cp_dir.clone();
        *dev.dump_handler.borrow_mut() = Some(Box::new(move |idx| {
            match idx {
            0 => r#"<hierarchy><node resource-id="identifierId" class="android.widget.EditText" bounds="[50,626][670,736]" /><node text="Далее" content-desc="" class="android.widget.Button" bounds="[504,1392][680,1448]" /></hierarchy>"#.to_owned(),
            1 => r#"<hierarchy><node text="Подтвердите свою личность" /><node text="Докажите, что вы не робот" /><node resource-id="recaptcha-anchor" class="android.widget.CheckBox" bounds="[74,792][130,850]" /><node text="Далее" content-desc="" class="android.widget.Button" bounds="[504,1392][680,1448]" /></hierarchy>"#.to_owned(),
            2 => {
                if let Some(cp) = get_checkpoint(&dump_dir, "DEV_RESUME") {
                    dump_seen.borrow_mut().push(cp);
                }
                r#"<hierarchy><node text="Подтвердите свою личность" /><node text="Докажите, что вы не робот" /><node resource-id="recaptcha-anchor" class="android.widget.CheckBox" bounds="[74,792][130,850]" /><node text="Далее" content-desc="" class="android.widget.Button" bounds="[504,1392][680,1448]" /></hierarchy>"#.to_owned()
            }
            3 => r#"<hierarchy><node text="Enter your password" class="android.widget.EditText" bounds="[50,626][670,736]" /><node text="Далее" content-desc="" class="android.widget.Button" bounds="[504,1392][680,1448]" /></hierarchy>"#.to_owned(),
            _ => {
                dump_signed.set(true);
                r#"<hierarchy><node text="Signed in" /></hierarchy>"#.to_owned()
            }
        }
        }));
        let acc_signed = signed_in.clone();
        *dev.accounts_handler.borrow_mut() = Some(Box::new(move || {
            if acc_signed.get() {
                "  Account {name=us.resume@gmail.com, type=com.google}\n".to_owned()
            } else {
                "  Accounts: 0\n".to_owned()
            }
        }));
        let env = FakeEnv::new("us.resume@gmail.com", "secret-pass", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "US".to_owned(),
            target_days: 7,
            strict_env: true,
            ..Default::default()
        };
        let res = run(
            "DEV_RESUME",
            &opts,
            &dev,
            &env,
            &store,
            &|| false,
            &mut |_| {},
        );
        assert_eq!(res["status"], "succeeded", "res={res}");
        let am_starts = dev
            .shell_calls
            .borrow()
            .iter()
            .filter(|cmd| cmd.starts_with("am start"))
            .count();
        assert_eq!(am_starts, 1);
        {
            let seen = checkpoint_seen.borrow();
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].reason, "challenge");
        }
        assert!(get_checkpoint(dir.path(), "DEV_RESUME").is_none());
        assert_eq!(
            *dev.typed_texts.borrow(),
            vec!["us.resume@gmail.com".to_owned(), "secret-pass".to_owned()]
        );
        let notes = env.notifications.borrow().join(" ");
        assert!(
            notes.contains("капча") || notes.contains("Пауза") || notes.contains("⏸"),
            "notes={notes}"
        );
    }

    #[test]
    fn already_signed_device_switches_wrong_browser_account_via_chooser() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let dev = FakeDevice::new();
        *dev.timezone.borrow_mut() = "Europe/Berlin".to_owned();
        *dev.locale.borrow_mut() = "de-DE".to_owned();
        *dev.accounts_dump.borrow_mut() =
            "  Account {name=other.user@gmail.com, type=com.google}\n  Account {name=target.user@gmail.com, type=com.google}\n"
                .to_owned();
        *dev.ui_queue.borrow_mut() = VecDeque::from(vec![
            r#"<hierarchy><node text="Google Chrome" /></hierarchy>"#.to_owned(),
            r#"<hierarchy><node text="other.user@gmail.com" bounds="[100,300][600,380]" /></hierarchy>"#.to_owned(),
            r#"<hierarchy><node text="Choose an account" /><node text="target.user@gmail.com" clickable="true" bounds="[100,500][600,600]" /></hierarchy>"#.to_owned(),
            r#"<hierarchy><node text="target.user@gmail.com" /></hierarchy>"#.to_owned(),
            r#"<hierarchy><node text="Google Account target.user@gmail.com" /></hierarchy>"#.to_owned(),
        ]);
        *dev.default_ui.borrow_mut() =
            r#"<hierarchy><node text="Google Account target.user@gmail.com" /></hierarchy>"#
                .to_owned();
        let env = FakeEnv::new("target.user@gmail.com", "secret", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "DE".to_owned(),
            target_days: 7,
            session_minutes: Some(1),
            strict_env: true,
            ..Default::default()
        };
        let res = run(
            "DEV_SWITCH",
            &opts,
            &dev,
            &env,
            &store,
            &|| false,
            &mut |_| {},
        );
        assert_eq!(res["status"], "succeeded", "res={res}");
        let urls = dev.opened_urls.borrow();
        assert!(
            urls.iter().any(|url| url.contains("AccountChooser")),
            "urls={urls:?}"
        );
        let taps = dev.actions.borrow();
        assert!(
            taps.iter().any(|action| action == "tap:350,550"),
            "actions={taps:?}"
        );
    }

    #[test]
    fn eu_profiles_and_consent_dma_and_age_verification() {
        for code in ["DE", "NL", "GB", "FR", "PL", "BG"] {
            let profile = region_profile(code).unwrap();
            assert!(profile.search_topics.len() >= 6, "{code}");
            assert!(profile.youtube_topics.len() >= 4, "{code}");
            assert!(profile.maps_queries.len() >= 4, "{code}");
        }
        assert!(is_age_verification_screen(
            r#"<hierarchy><node text="Alter bestätigen 18+" /></hierarchy>"#
        ));
        assert!(is_age_verification_screen(
            r#"<hierarchy><node text="Veuillez vérifier votre âge" /></hierarchy>"#
        ));
        assert!(is_age_verification_screen(
            r#"<hierarchy><node text="Confirm you are an adult" /></hierarchy>"#
        ));
        assert!(!is_age_verification_screen(
            r#"<hierarchy><node text="ETF Sparplan Vergleich" /></hierarchy>"#
        ));

        let consent_dev = FakeDevice::new();
        *consent_dev.ui_queue.borrow_mut() = VecDeque::from(vec![
            r#"<hierarchy><node text="Bevor Sie zu Google weitergehen" /><node text="Alle akzeptieren" bounds="[100,800][500,900]" /></hierarchy>"#.to_owned(),
            r#"<hierarchy><node text="Verknüpfte Google-Dienste" /><node text="Alle Dienste verknüpfen" bounds="[120,900][520,1000]" /></hierarchy>"#.to_owned(),
            r#"<hierarchy><node text="Нормальная выдача без баннера" /></hierarchy>"#.to_owned(),
        ]);
        let consent_env = FakeEnv::new("x@gmail.com", "pw", None);
        let tapped = dismiss_eu_consent_or_dma(&consent_dev, &consent_env, &|| false, 3);
        assert!(tapped);
        assert_eq!(
            *consent_dev.actions.borrow(),
            vec!["tap:300,850".to_owned(), "tap:320,950".to_owned()]
        );

        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        for day in 1..=3 {
            store
                .record_session(
                    ENTRY,
                    "DEV_EU4",
                    "DE",
                    7,
                    day,
                    "search_and_news",
                    false,
                    "android_settings",
                    true,
                    true,
                    Some(&format!("2026-12-0{day}")),
                )
                .unwrap();
        }
        let dev = FakeDevice::new();
        *dev.timezone.borrow_mut() = "Europe/Berlin".to_owned();
        *dev.locale.borrow_mut() = "de-DE".to_owned();
        *dev.accounts_dump.borrow_mut() =
            "  Account {name=adult.de@gmail.com, type=com.google}\n".to_owned();
        let age_xml = r#"<hierarchy><node text="Alter bestätigen 18+" /></hierarchy>"#;
        let normal_xml = r#"<hierarchy><node text="adult.de@gmail.com" /></hierarchy>"#;
        let cp_seen = Rc::new(Cell::new(false));
        let age_cleared = Rc::new(Cell::new(false));
        let cp_dir = dir.path().to_path_buf();
        let h_cp_seen = cp_seen.clone();
        let h_age_cleared = age_cleared.clone();
        *dev.dump_handler.borrow_mut() = Some(Box::new(move |_idx| {
            if h_age_cleared.get() {
                return normal_xml.to_owned();
            }
            if get_checkpoint(&cp_dir, "DEV_EU4").is_some() {
                if !h_cp_seen.get() {
                    h_cp_seen.set(true);
                    return age_xml.to_owned();
                }
                h_age_cleared.set(true);
                return normal_xml.to_owned();
            }
            age_xml.to_owned()
        }));
        let env = FakeEnv::new("adult.de@gmail.com", "secret", None);
        let resume_dir = dir.path().to_path_buf();
        *env.on_sleep.borrow_mut() = Some(Box::new(move |_| {
            if get_checkpoint(&resume_dir, "DEV_EU4").is_some() {
                let _ = mark_checkpoint_resumed(&resume_dir, "DEV_EU4");
            }
        }));
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "DE".to_owned(),
            target_days: 7,
            session_minutes: Some(1),
            strict_env: true,
            force_session: true,
            ..Default::default()
        };
        let res = run("DEV_EU4", &opts, &dev, &env, &store, &|| false, &mut |_| {});
        assert_eq!(res["status"], "succeeded", "res={res}");
        let urls = dev.opened_urls.borrow();
        assert!(
            urls.iter()
                .any(|url| url.contains("youtube.com/results?search_query=")),
            "urls={urls:?}"
        );
        assert!(!urls.iter().any(|url| url.contains("%2B")), "urls={urls:?}");
        let notes = env.notifications.borrow().join(" ");
        assert!(notes.contains("возраст"), "notes={notes}");
        assert!(get_checkpoint(dir.path(), "DEV_EU4").is_none());
    }

    #[test]
    fn totp_2fa_auto_entry_during_login() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let dev = FakeDevice::new();
        let signed_in = Rc::new(Cell::new(false));
        let dump_flag = signed_in.clone();
        *dev.dump_handler.borrow_mut() = Some(Box::new(move |idx| {
            match idx {
            0 => r#"<node class="android.widget.EditText" bounds="[100,400][900,500]" />"#
                .to_owned(),
            1 => r#"<node text="Enter your password" class="android.widget.EditText" bounds="[100,400][900,500]" />"#
                .to_owned(),
            2 => {
                dump_flag.set(true);
                r#"<node text="Google Authenticator 6-digit code" class="android.widget.EditText" bounds="[100,400][900,500]" />"#
                    .to_owned()
            }
            _ => r#"<hierarchy><node text="Signed in us.2fa@gmail.com" /></hierarchy>"#.to_owned(),
        }
        }));
        let acc_flag = signed_in.clone();
        *dev.accounts_handler.borrow_mut() = Some(Box::new(move || {
            if acc_flag.get() {
                "  Account {name=us.2fa@gmail.com, type=com.google}\n".to_owned()
            } else {
                "  Accounts: 0\n".to_owned()
            }
        }));
        let env = FakeEnv::new(
            "us.2fa@gmail.com",
            "secret",
            Some("JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP"),
        );
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "US".to_owned(),
            target_days: 7,
            session_minutes: Some(1),
            strict_env: true,
            ..Default::default()
        };
        let res = run("DEV_2FA", &opts, &dev, &env, &store, &|| false, &mut |_| {});
        assert_eq!(res["status"], "succeeded", "res={res}");
        let typed = dev.typed_texts.borrow();
        assert!(typed.iter().any(|text| text == "us.2fa@gmail.com"));
        assert!(typed.iter().any(|text| text == "secret"));
        assert!(typed
            .iter()
            .any(|text| { text.len() == 6 && text.chars().all(|ch| ch.is_ascii_digit()) }));
    }

    #[test]
    fn browser_route_signs_in_with_totp_and_clears_fre() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let dev = FakeDevice::new();
        *dev.accounts_dump.borrow_mut() = String::new();
        *dev.dumpsys_window.borrow_mut() =
            "mCurrentFocus=Window{com.android.chrome/org.chromium.chrome.browser.ChromeTabbedActivity}"
                .to_owned();
        *dev.ui_queue.borrow_mut() = VecDeque::from(vec![
            r#"<hierarchy><node text="Accept &amp; continue" clickable="true" class="android.widget.Button" bounds="[100,1800][500,1920]" /></hierarchy>"#.to_owned(),
            r#"<hierarchy><node text="Sign in" clickable="true" class="android.widget.Button" bounds="[100,1800][500,1920]" /></hierarchy>"#.to_owned(),
            r#"<hierarchy><node text="Email or phone" class="android.widget.EditText" bounds="[100,400][900,520]" /><node text="Next" clickable="true" class="android.widget.Button" bounds="[600,1200][950,1320]" /></hierarchy>"#.to_owned(),
            r#"<hierarchy><node text="Enter your password" class="android.widget.EditText" password="true" bounds="[100,400][900,520]" /><node text="Next" clickable="true" class="android.widget.Button" bounds="[600,1200][950,1320]" /></hierarchy>"#.to_owned(),
            r#"<hierarchy><node text="2-Step Verification Enter code" class="android.widget.TextView" bounds="[100,200][900,320]" /><node text="Code" class="android.widget.EditText" bounds="[100,420][900,520]" /><node text="Next" clickable="true" class="android.widget.Button" bounds="[600,1200][950,1320]" /></hierarchy>"#.to_owned(),
            r#"<hierarchy><node text="Google Search" class="android.widget.TextView" bounds="[100,200][600,280]" /></hierarchy>"#.to_owned(),
        ]);
        let env = FakeEnv::new(
            "browser.user@gmail.com",
            "Pass4Browser!",
            Some("JBSWY3DPEHPK3PXP"),
        );
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "US".to_owned(),
            auth_route: "browser".to_owned(),
            session_minutes: Some(1),
            ..Default::default()
        };
        let res = run(
            "DEV_BROWSER",
            &opts,
            &dev,
            &env,
            &store,
            &|| false,
            &mut |_| {},
        );
        assert_eq!(res["status"], "succeeded", "res={res}");
        let typed = dev.typed_texts.borrow();
        assert!(typed.iter().any(|text| text == "browser.user@gmail.com"));
        assert!(typed.iter().any(|text| text == "Pass4Browser!"));
        assert!(typed
            .iter()
            .any(|text| { text.len() == 6 && text.chars().all(|ch| ch.is_ascii_digit()) }));
    }

    #[test]
    fn cancelled_run_returns_cancelled_immediately() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let dev = FakeDevice::new();
        let env = FakeEnv::new("user@gmail.com", "pw", None);
        let flag = AtomicBool::new(true);
        let opts = WarmupOptions::default();
        let res = run(
            "phone-c",
            &opts,
            &dev,
            &env,
            &store,
            &|| flag.load(Ordering::Relaxed),
            &mut |_| {},
        );
        assert_eq!(res["status"], "cancelled");
        assert_eq!(res["safe_retry"], true);
    }

    #[test]
    fn network_unverified_is_preserved_in_preflight_and_guard() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let mut dev = FakeDevice::new();
        dev.network_default = Err("NETWORK_UNVERIFIED");
        let env = FakeEnv::new("user@gmail.com", "pw", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "DE".to_owned(),
            session_minutes: Some(1),
            ..Default::default()
        };
        let res = run("DEV_NET", &opts, &dev, &env, &store, &|| false, &mut |_| {});
        assert_eq!(res["status"], "failed");
        assert_eq!(res["code"], "NETWORK_UNVERIFIED");
        let notes = env.notifications.borrow().join("\n");
        assert!(notes.contains("NETWORK_UNVERIFIED"), "notes={notes}");
        assert!(!notes.contains("страна внешнего IP не соответствует"));

        let params = WarmupParams {
            device_id: "DEV_NET",
            account_entry_id: ENTRY,
            profile: region_profile("DE").unwrap(),
            days_goal: 7,
            current_day: 4,
            rule: crate::google_warmup_store::get_day_rule(4, 7),
            auth_route: "android_settings",
            strict_env: true,
            tg_notify: true,
            minutes_goal: 1.0,
            browser_pkg: Some("com.android.chrome"),
            base_dir: dir.path(),
            checkpoint_timeout: Some(0.0),
            run_mode: "hybrid",
        };
        let acc = AccountCredentials {
            login: zeroize::Zeroizing::new("user@gmail.com".into()),
            password: zeroize::Zeroizing::new("pw".into()),
            totp_secret: None,
        };
        assert_eq!(
            guard_ip_and_account(&dev, &env, &params, &acc, &|| false),
            Err("NETWORK_UNVERIFIED")
        );
    }

    #[test]
    fn consent_helper_propagates_input_outcome_unknown() {
        struct StuckTapDevice;
        impl WarmupDevice for StuckTapDevice {
            fn check_transport(&self) -> Result<(), &'static str> {
                Ok(())
            }
            fn shell(&self, cmd: &str, _timeout_secs: u64) -> Result<String, &'static str> {
                if cmd.starts_with("cat ") {
                    Ok(r#"<hierarchy><node text="Bevor Sie zu Google weitergehen" /><node text="Alle akzeptieren" bounds="[100,800][500,900]" /></hierarchy>"#.into())
                } else {
                    Ok(String::new())
                }
            }
            fn write_env(&self, _cmd: &str, _action: &str) -> Result<(), &'static str> {
                Ok(())
            }
            fn input_tap(&self, _x: u32, _y: u32) -> Result<(), &'static str> {
                Err(INPUT_OUTCOME_UNKNOWN)
            }
            fn input_swipe(
                &self,
                _x1: u32,
                _y1: u32,
                _x2: u32,
                _y2: u32,
                _duration_ms: u32,
            ) -> Result<(), &'static str> {
                Ok(())
            }
            fn input_key(&self, _key: u32) -> Result<(), &'static str> {
                Ok(())
            }
            fn input_text(&self, _text: &str) -> Result<(), &'static str> {
                Ok(())
            }
            fn launch_app(&self, _package: &str) -> Result<(), &'static str> {
                Ok(())
            }
            fn open_url(&self, _url: &str, _package: Option<&str>) -> Result<(), &'static str> {
                Ok(())
            }
            fn package_installed(&self, _package: &str) -> Result<bool, &'static str> {
                Ok(true)
            }
            fn check_network(&self, _region: &str, _max_age_secs: i64) -> Result<(), &'static str> {
                Ok(())
            }
        }
        let env = FakeEnv::new("user@gmail.com", "pw", None);
        assert_eq!(
            dismiss_eu_consent_or_dma_checked(&StuckTapDevice, &env, &|| false, 3),
            Err(INPUT_OUTCOME_UNKNOWN)
        );
    }

    #[test]
    fn country_association_url_uses_account_chooser_not_u1() {
        let url = country_association_chooser_url("target.de@gmail.com");
        assert!(url.contains("AccountChooser?Email=target.de%40gmail.com"));
        assert!(!url.contains("/u/1/"));
        assert!(url.contains("country-association-form"));
    }

    #[test]
    fn run_region_check_parses_mismatch_and_submits_appeal() {
        let dir = TempDir::new().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let _ = store
            .prepare_session(
                ENTRY,
                "DEV_REG",
                "DE",
                7,
                "android_settings",
                true,
                true,
                true,
                false,
                Some("2026-12-20"),
            )
            .unwrap();
        let dev = FakeDevice::new();
        *dev.ui_queue.borrow_mut() = VecDeque::from(vec![
            r#"<hierarchy><node text="Current country version: Russia" /><node content-desc="Google Account: Target (target.de@gmail.com)" /></hierarchy>"#.into(),
            r#"<hierarchy><node text="Select country" /><node text="Germany" bounds="[100,400][500,480]" /><node text="I permanently live in" bounds="[100,520][500,600]" /></hierarchy>"#.into(),
            r#"<hierarchy><node text="Germany" /><node text="I permanently live in" bounds="[100,520][500,600]" /><node text="Submit" bounds="[100,900][500,980]" /></hierarchy>"#.into(),
            r#"<hierarchy><node text="Submit" bounds="[100,900][500,980]" /></hierarchy>"#.into(),
            r#"<hierarchy><node text="Thank you for contacting Google. We received your request." /></hierarchy>"#.into(),
        ]);
        let env = FakeEnv::new("target.de@gmail.com", "pw", None);
        let opts = WarmupOptions {
            account_entry_id: ENTRY.to_owned(),
            region: "DE".to_owned(),
            ..Default::default()
        };
        let res = run_region_check(
            "DEV_REG",
            &opts,
            true,
            &dev,
            &env,
            &store,
            &|| false,
            &mut |_| {},
        );
        assert_eq!(res["status"], "succeeded", "res={res}");
        let saved = store.get(ENTRY).unwrap().unwrap();
        assert_eq!(saved.region_status.detected_code, "RU");
        assert_eq!(saved.region_status.state, "appeal_submitted");
        assert!(!saved.region_status.appeal_submitted_at.is_empty());
    }

    #[test]
    fn continuous_nighttime_and_wave_scheduling_respect_region_timezone() {
        use chrono::TimeZone;
        let de = region_profile("DE").unwrap();
        // 2026-12-27 01:00 UTC -> 02:00 CET (nighttime in DE)
        let night = chrono::Utc.with_ymd_and_hms(2026, 12, 27, 1, 0, 0).unwrap();
        assert!(is_region_nighttime(de, night));
        let (next, is_sleep) = next_wave_time_utc(de, night, false);
        assert!(is_sleep);
        assert!(next > night);

        // 2026-12-27 12:00 UTC -> 13:00 CET (daytime in DE)
        let noon = chrono::Utc
            .with_ymd_and_hms(2026, 12, 27, 12, 0, 0)
            .unwrap();
        assert!(!is_region_nighttime(de, noon));
        let (rest_next, rest_sleep) = next_wave_time_utc(de, noon, false);
        assert!(!rest_sleep);
        assert!(rest_next > noon);
        assert!(rest_next - noon >= chrono::Duration::minutes(40));
        assert!(rest_next - noon <= chrono::Duration::minutes(240));

        // Multiple remaining waves pack tighter across the waking window.
        let (many_next, many_sleep) = next_wave_time_utc_smart(de, noon, false, 4);
        assert!(!many_sleep);
        assert!(many_next - noon >= chrono::Duration::minutes(40));
        assert!(many_next - noon <= chrono::Duration::minutes(200));

        // When day quota is done, always sleep until next morning.
        let (done_next, done_sleep) = next_wave_time_utc(de, noon, true);
        assert!(done_sleep);
        assert!(done_next > noon + chrono::Duration::hours(12));
    }
}
