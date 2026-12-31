//! Autonomous 24/7 Instagram warmup scenario (`com.instagram.android`).
//!
//! Designed to run alongside `google_warmup` on the same device using its own
//! `instagram_warmup_plans.json` state file, strict zero-leak live IP checks
//! (`max_age_secs = 0` preflight, `30` s mid-wave), reusable `script_tools`
//! helpers, Reels-first multi-day progression, nighttime sleep in the target
//! region's timezone, and clean RAM release via `restart_app` after each wave.

use crate::google_warmup::{
    is_region_nighttime, next_morning_utc, next_wave_time_utc_smart, region_profile,
    AccountCredentials, WarmupDevice, WarmupEnv,
};
use crate::google_warmup_store::{
    daily_target_waves, normalize_run_mode, region_today_str, PlanError, PlanStore,
};
use crate::script_tools::{
    check_package, dismiss_consent_and_popups, human_scroll_and_read, preflight_health,
    restart_app, screen_wake_safe, storage_janitor, totp_code, ToolContext, ToolHost,
    ToolInputHost, ToolStatus,
};
use crate::warmup_helpers::{find_action_button, parse_screen_dimensions, url_encode_query};
use serde_json::{json, Value};

pub const SCENARIO_ID: &str = "instagram_warmup";
pub const SCENARIO_VERSION: &str = "1.0.0";
pub const INSTAGRAM_PACKAGE: &str = "com.instagram.android";

pub const STEP_TRANSPORT: &str = "transport";
pub const STEP_ACCOUNT_LOOKUP: &str = "account_lookup";
pub const STEP_PLAN_CHECK: &str = "plan_check";
pub const STEP_NETWORK_PREFLIGHT: &str = "network_preflight";
pub const STEP_PREFLIGHT_TOOLS: &str = "ig_preflight";
pub const STEP_APP_LAUNCH: &str = "ig_launch";
pub const STEP_AUTH_CHECK: &str = "ig_auth";
pub const STEP_FEED_REELS: &str = "ig_reels";
pub const STEP_CLEANUP: &str = "ig_cleanup";

const NETWORK_COUNTRY_MISMATCH: &str = "NETWORK_COUNTRY_MISMATCH";
const ACCOUNT_NOT_ASSIGNED: &str = "ACCOUNT_NOT_ASSIGNED";
const APP_NOT_INSTALLED: &str = "APP_NOT_INSTALLED";
const IG_ACTION_BLOCKED: &str = "IG_ACTION_BLOCKED";
const IG_CHECKPOINT_REQUIRED: &str = "IG_CHECKPOINT_REQUIRED";
const IG_AUTH_REQUIRED: &str = "IG_AUTH_REQUIRED";
const PROBE_FAILED: &str = "PROBE_FAILED";

const CHECKPOINT_KEYWORDS: &[&str] = &[
    "confirm it's you",
    "help us confirm you own this account",
    "suspicious login",
    "we detected unusual activity",
    "upload a photo",
    "video selfie",
    "security code",
    "enter confirmation code",
    "bestätige, dass du",
    "ungewöhnliche aktivität",
    "подтвердите, что это вы",
    "подозрительная попытка входа",
    "необычная активность",
    "captcha",
    "i'm not a robot",
];

const ACTION_BLOCK_KEYWORDS: &[&str] = &[
    "try again later",
    "we restrict certain activity",
    "action blocked",
    "повторите попытку позже",
    "мы ограничиваем некоторые действия",
    "действие заблокировано",
    "versuche es später erneut",
    "bestimmte aktivitäten",
];

const LOGIN_SCREEN_KEYWORDS: &[&str] = &[
    "log in",
    "create new account",
    "forgot password",
    "войти",
    "создать новый аккаунт",
    "anmelden",
    "neues konto erstellen",
];

const TWO_FA_KEYWORDS: &[&str] = &[
    "authentication app",
    "6-digit code",
    "two-factor",
    "enter the code",
    "приложение для аутентификации",
    "код безопасности",
    "authentifizierungs-app",
];

const LIKE_BUTTON_LABELS: &[&str] = &["Like", "Нравится", "Gefällt mir", "J'aime", "Vind ik leuk"];
const SAVE_BUTTON_LABELS: &[&str] = &["Save", "Сохранить", "Speichern", "Enregistrer", "Opslaan"];
const REELS_TAB_LABELS: &[&str] = &["Reels", "Видео Reels"];
const SEARCH_TAB_LABELS: &[&str] = &[
    "Search and explore",
    "Поиск и интересное",
    "Suchen und Entdecken",
    "Suchen und entdecken",
];
const HOME_TAB_LABELS: &[&str] = &["Home", "Главная", "Startseite"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgDayRule {
    pub phase: &'static str,
    pub target_waves: u32,
    pub wave_minutes: u32,
    pub watch_reels: bool,
    pub visit_explore: bool,
    pub max_likes_per_wave: u32,
    pub max_saves_per_wave: u32,
}

/// Scales warmup intensity naturally from day 1 through day 30+.
pub fn ig_day_rule(day: u32) -> IgDayRule {
    match day {
        0..=2 => IgDayRule {
            phase: "observe",
            target_waves: 2,
            wave_minutes: 6,
            watch_reels: day >= 2,
            visit_explore: false,
            max_likes_per_wave: 0,
            max_saves_per_wave: 0,
        },
        3..=5 => IgDayRule {
            phase: "reels_and_explore",
            target_waves: 3,
            wave_minutes: 8,
            watch_reels: true,
            visit_explore: true,
            max_likes_per_wave: 3,
            max_saves_per_wave: 1,
        },
        6..=14 => IgDayRule {
            phase: "active_social",
            target_waves: 3,
            wave_minutes: 10,
            watch_reels: true,
            visit_explore: true,
            max_likes_per_wave: 5,
            max_saves_per_wave: 2,
        },
        _ => IgDayRule {
            phase: "mature",
            target_waves: 4,
            wave_minutes: 10,
            watch_reels: true,
            visit_explore: true,
            max_likes_per_wave: 7,
            max_saves_per_wave: 3,
        },
    }
}

pub fn search_topics_for_region(region: &str) -> &'static [&'static str] {
    match region.trim().to_ascii_uppercase().as_str() {
        "DE" => &[
            "kaffee berlin",
            "reisen europa",
            "architektur muenchen",
            "fitness rezepte",
            "fotografie hamburg",
            "design interior",
        ],
        "GB" => &[
            "london coffee",
            "uk travel",
            "home cooking",
            "fitness workout",
            "street photography",
            "interior design",
        ],
        "FR" => &[
            "paris cafe",
            "voyage europe",
            "cuisine maison",
            "photographie",
            "architecture",
        ],
        "NL" => &[
            "amsterdam coffee",
            "reizen europa",
            "interieur design",
            "koken recepten",
            "fotografie",
        ],
        _ => &[
            "specialty coffee",
            "travel photography",
            "healthy recipes",
            "architecture",
            "fitness routine",
            "interior design",
        ],
    }
}

#[derive(Debug, Clone)]
pub struct IgWarmupOptions {
    pub account_entry_id: String,
    pub region: String,
    pub target_days: u32,
    pub wave_minutes: Option<u32>,
    pub run_mode: String,
    pub force_session: bool,
    pub tg_notify: bool,
}

impl Default for IgWarmupOptions {
    fn default() -> Self {
        Self {
            account_entry_id: String::new(),
            region: "DE".to_owned(),
            target_days: 7,
            wave_minutes: None,
            run_mode: "continuous".to_owned(),
            force_session: false,
            tg_notify: true,
        }
    }
}

struct IgToolHost<'a> {
    device: &'a dyn WarmupDevice,
    env: &'a dyn WarmupEnv,
    cancelled: &'a dyn Fn() -> bool,
}

impl ToolHost for IgToolHost<'_> {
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

impl ToolInputHost for IgToolHost<'_> {
    fn input_tap(&self, x: u32, y: u32) -> Result<(), &'static str> {
        self.device.input_tap(x, y)
    }
    fn input_swipe(
        &self,
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        duration_ms: u32,
    ) -> Result<(), &'static str> {
        self.device.input_swipe(x1, y1, x2, y2, duration_ms)
    }
    fn input_key(&self, key: u32) -> Result<(), &'static str> {
        self.device.input_key(key)
    }
    fn sleep(&self, seconds: f64) -> bool {
        self.env.sleep(seconds, self.cancelled)
    }
}

fn rand_u32(bound: u32) -> u32 {
    if bound == 0 {
        return 0;
    }
    let mut bytes = [0u8; 4];
    let _ = getrandom::fill(&mut bytes);
    u32::from_le_bytes(bytes) % bound
}

fn dump_ui_xml(device: &dyn WarmupDevice) -> String {
    if device
        .shell("uiautomator dump /data/local/tmp/window_dump.xml", 8)
        .is_err()
    {
        return String::new();
    }
    device
        .shell("cat /data/local/tmp/window_dump.xml", 5)
        .unwrap_or_default()
}

fn contains_any_kw(lowered: &str, kws: &[&str]) -> bool {
    kws.iter().any(|k| lowered.contains(k))
}

fn screen_size(device: &dyn WarmupDevice) -> (u32, u32) {
    let raw = device.shell("wm size", 5).unwrap_or_default();
    parse_screen_dimensions(&raw)
}

fn guard_network_strict(
    device: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    device_id: &str,
    region: &str,
    max_age_secs: i64,
    notify: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), &'static str> {
    let mut attempt = 0u8;
    loop {
        match device.check_network(region, max_age_secs) {
            Ok(()) => return Ok(()),
            Err("TIMEOUT" | "NETWORK_UNVERIFIED" | "IP_PROBE_EMPTY")
                if attempt < 3 && !cancelled() =>
            {
                attempt += 1;
                if !env.sleep(15.0, cancelled) {
                    return Err("CANCELLED");
                }
            }
            Err(code) => {
                if notify && code != "CANCELLED" {
                    let reason = match code {
                        NETWORK_COUNTRY_MISMATCH => "страна IP не совпадает с целевым регионом",
                        "VPN_OFF" => "VPN (V2Box) выключен",
                        "IP_PROBE_EMPTY" => "сервисы проверки IP не вернули ответ",
                        _ => "не удалось подтвердить внешний IP",
                    };
                    env.notify(&format!(
                        "🚨 [{device_id}] Instagram ({region}): стоп из-за сети — {reason} ({code})."
                    ));
                }
                return Err(code);
            }
        }
    }
}

fn record_step(
    steps: &mut Vec<Value>,
    result: &mut Value,
    on_step: &mut dyn FnMut(&Value),
    id: &'static str,
    ok: bool,
    code: Option<&'static str>,
) {
    let status = if ok { "succeeded" } else { "failed" };
    let mut entry = json!({ "id": id, "status": status });
    if let Some(c) = code {
        entry["code"] = json!(c);
    }
    on_step(&entry);
    steps.push(entry);
    result["steps"] = json!(steps);
    result["step"] = json!(id);
    result["status"] = json!(status);
    result["code"] = match code {
        Some(c) => json!(c),
        None => Value::Null,
    };
    result["safe_retry"] = json!(!matches!(
        code,
        Some("USB_SESSION_CHANGED" | "INPUT_OUTCOME_UNKNOWN")
    ));
    if ok {
        result["last_ok_step"] = json!(id);
    }
}

/// Runs one autonomous wave (or daily session) of Instagram warmup.
pub fn run(
    device_id: &str,
    options: &IgWarmupOptions,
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
    let clean_region = if options.region.trim().is_empty() {
        "DE".to_owned()
    } else {
        options.region.trim().to_ascii_uppercase()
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
    let run_mode = normalize_run_mode(&options.run_mode);
    let notify = |msg: &str| {
        if options.tg_notify {
            env.notify(msg);
        }
    };

    let mut steps = Vec::new();
    let mut result = json!({
        "device_id": device_id,
        "route": "usb",
        "steps": [],
        "safe_retry": true,
    });

    // 1. Transport
    if let Err(code) = device.check_transport() {
        record_step(
            &mut steps,
            &mut result,
            on_step,
            STEP_TRANSPORT,
            false,
            Some(code),
        );
        return result;
    }
    record_step(&mut steps, &mut result, on_step, STEP_TRANSPORT, true, None);

    // 2. Account lookup
    let account: AccountCredentials = match env.load_account(&options.account_entry_id) {
        Ok(acc) if !acc.login.trim().is_empty() => acc,
        Ok(_) => {
            record_step(
                &mut steps,
                &mut result,
                on_step,
                STEP_ACCOUNT_LOOKUP,
                false,
                Some(ACCOUNT_NOT_ASSIGNED),
            );
            return result;
        }
        Err(code) => {
            record_step(
                &mut steps,
                &mut result,
                on_step,
                STEP_ACCOUNT_LOOKUP,
                false,
                Some(code),
            );
            return result;
        }
    };
    record_step(
        &mut steps,
        &mut result,
        on_step,
        STEP_ACCOUNT_LOOKUP,
        true,
        None,
    );

    // 3. Plan check + nighttime sleep window in target region timezone
    let now_utc = chrono::Utc::now();
    let region_today = region_today_str(profile.timezone, now_utc);
    let (current_day, _already_done) = match plan_store.prepare_session_with_mode(
        &options.account_entry_id,
        device_id,
        profile.code,
        days_goal,
        "app",
        false,
        options.tg_notify,
        true,
        options.force_session,
        run_mode,
        Some(&region_today),
    ) {
        Ok((day, _, done)) => (day, done),
        Err(PlanError::Probe(code)) => {
            record_step(
                &mut steps,
                &mut result,
                on_step,
                STEP_PLAN_CHECK,
                false,
                Some(code),
            );
            return result;
        }
        Err(PlanError::Store(_)) => {
            record_step(
                &mut steps,
                &mut result,
                on_step,
                STEP_PLAN_CHECK,
                false,
                Some(PROBE_FAILED),
            );
            return result;
        }
    };
    record_step(
        &mut steps,
        &mut result,
        on_step,
        STEP_PLAN_CHECK,
        true,
        None,
    );

    if run_mode == "continuous" && !options.force_session {
        if is_region_nighttime(profile, now_utc) {
            let wake_utc = next_morning_utc(profile, now_utc);
            let wake_iso = wake_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let wake_hhmm = wake_utc
                .with_timezone(&chrono::Local)
                .format("%H:%M")
                .to_string();
            let _ = plan_store.set_activity(
                &options.account_entry_id,
                &format!("Ночной сон до {wake_hhmm}"),
                Some(&wake_iso),
                Some("sleep"),
                Some("Автономный ночной сон Instagram"),
            );
            result["status"] = json!("succeeded");
            return result;
        }
        let google_peer =
            PlanStore::new(plan_store.path().with_file_name("google_warmup_plans.json"));
        if let Some(until) = google_peer.peer_cooldown_until(device_id, now_utc, 180) {
            let until_iso = until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let until_hhmm = until
                .with_timezone(&chrono::Local)
                .format("%H:%M")
                .to_string();
            let _ = plan_store.set_activity(
                &options.account_entry_id,
                &format!("Пауза после Google до {until_hhmm}"),
                Some(&until_iso),
                Some("defer"),
                Some(&format!(
                    "Отложено до {until_hhmm}: только что завершил работу Google"
                )),
            );
            result["status"] = json!("succeeded");
            return result;
        }
    }

    // 4. Strict zero-leak live IP check BEFORE opening Instagram
    if let Err(code) = guard_network_strict(
        device,
        env,
        device_id,
        profile.code,
        0,
        options.tg_notify,
        cancelled,
    ) {
        record_step(
            &mut steps,
            &mut result,
            on_step,
            STEP_NETWORK_PREFLIGHT,
            false,
            Some(code),
        );
        return result;
    }
    record_step(
        &mut steps,
        &mut result,
        on_step,
        STEP_NETWORK_PREFLIGHT,
        true,
        None,
    );

    // 5. Preflight tools: wake screen, health check, storage cleanup if tight, check package
    let host = IgToolHost {
        device,
        env,
        cancelled,
    };
    let ctx = ToolContext::new();
    let (screen_w, screen_h) = screen_size(device);
    let _ = match preflight_health(&host, ctx) {
        Ok(h) => {
            if h.status == ToolStatus::Warning
                && h.warnings.iter().any(|w| w.contains("мало места"))
            {
                let _ = storage_janitor(&host, ctx);
            }
            h
        }
        Err(code) => {
            record_step(
                &mut steps,
                &mut result,
                on_step,
                STEP_PREFLIGHT_TOOLS,
                false,
                Some(code),
            );
            return result;
        }
    };
    match screen_wake_safe(&host, ctx, screen_w, screen_h) {
        Ok(out) if out.code == Some("SCREEN_LOCKED") => {
            notify(&format!(
                "🔒 [{device_id}] Instagram ({}): экран заблокирован PIN/паролем.",
                profile.code
            ));
            record_step(
                &mut steps,
                &mut result,
                on_step,
                STEP_PREFLIGHT_TOOLS,
                false,
                Some("SCREEN_LOCKED"),
            );
            return result;
        }
        Ok(_) => {}
        Err(code) => {
            record_step(
                &mut steps,
                &mut result,
                on_step,
                STEP_PREFLIGHT_TOOLS,
                false,
                Some(code),
            );
            return result;
        }
    }
    let (_, installed) = match check_package(&host, ctx, INSTAGRAM_PACKAGE) {
        Ok(pair) => pair,
        Err(code) => {
            record_step(
                &mut steps,
                &mut result,
                on_step,
                STEP_PREFLIGHT_TOOLS,
                false,
                Some(code),
            );
            return result;
        }
    };
    if !installed {
        notify(&format!(
            "📦 [{device_id}] Instagram не установлен ({INSTAGRAM_PACKAGE}). Установите из Google Play."
        ));
        record_step(
            &mut steps,
            &mut result,
            on_step,
            STEP_PREFLIGHT_TOOLS,
            false,
            Some(APP_NOT_INSTALLED),
        );
        return result;
    }
    record_step(
        &mut steps,
        &mut result,
        on_step,
        STEP_PREFLIGHT_TOOLS,
        true,
        None,
    );

    // 6. Launch full Instagram
    let _ = plan_store.set_activity(
        &options.account_entry_id,
        &format!("Запуск Instagram ({})", profile.code),
        None,
        None,
        None,
    );
    if let Err(code) = device.launch_app(INSTAGRAM_PACKAGE) {
        record_step(
            &mut steps,
            &mut result,
            on_step,
            STEP_APP_LAUNCH,
            false,
            Some(code),
        );
        return result;
    }
    if !env.sleep(3.5, cancelled) {
        result["status"] = json!("cancelled");
        return result;
    }
    let _ = dismiss_consent_and_popups(&host, ctx);
    record_step(
        &mut steps,
        &mut result,
        on_step,
        STEP_APP_LAUNCH,
        true,
        None,
    );

    // 7. Auth / checkpoint / action block verification
    let xml = dump_ui_xml(device);
    let lowered = xml.to_lowercase();
    if contains_any_kw(&lowered, CHECKPOINT_KEYWORDS) {
        notify(&format!(
            "🚨 [{device_id}] Instagram ({}) запросил проверку/чекпоинт для {}. Ставлю на паузу.",
            profile.code,
            account.login.as_str()
        ));
        let _ = plan_store.set_paused(&options.account_entry_id, true);
        record_step(
            &mut steps,
            &mut result,
            on_step,
            STEP_AUTH_CHECK,
            false,
            Some(IG_CHECKPOINT_REQUIRED),
        );
        return result;
    }
    if contains_any_kw(&lowered, ACTION_BLOCK_KEYWORDS) {
        notify(&format!(
            "⚠️ [{device_id}] Instagram ({}) временно ограничил действия (Try Again Later). Пауза.",
            profile.code
        ));
        let _ = plan_store.set_paused(&options.account_entry_id, true);
        record_step(
            &mut steps,
            &mut result,
            on_step,
            STEP_AUTH_CHECK,
            false,
            Some(IG_ACTION_BLOCKED),
        );
        return result;
    }
    if contains_any_kw(&lowered, TWO_FA_KEYWORDS) {
        if let Some(secret) = account.totp_secret.as_ref() {
            if let Ok((_, Some(_code))) = totp_code(secret.as_str(), None, ctx) {
                notify(&format!(
                    "🔑 [{device_id}] Instagram ({}) запросил 2FA-код — подтвердите вход на телефоне.",
                    profile.code
                ));
            }
        }
        record_step(
            &mut steps,
            &mut result,
            on_step,
            STEP_AUTH_CHECK,
            false,
            Some(IG_AUTH_REQUIRED),
        );
        return result;
    }
    if contains_any_kw(&lowered, LOGIN_SCREEN_KEYWORDS) {
        notify(&format!(
            "🔑 [{device_id}] Instagram ({}): требуется вход в аккаунт {}.",
            profile.code,
            account.login.as_str()
        ));
        let _ = plan_store.set_paused(&options.account_entry_id, true);
        record_step(
            &mut steps,
            &mut result,
            on_step,
            STEP_AUTH_CHECK,
            false,
            Some(IG_AUTH_REQUIRED),
        );
        return result;
    }
    record_step(
        &mut steps,
        &mut result,
        on_step,
        STEP_AUTH_CHECK,
        true,
        None,
    );

    // 8. Feed + Reels + Explore warmup with tight mid-wave IP check
    let rule = ig_day_rule(current_day);
    let mins = options
        .wave_minutes
        .unwrap_or(rule.wave_minutes)
        .clamp(1, 30);
    let deadline = env.now_secs() + f64::from(mins) * 60.0;
    let mut likes_done = 0u32;
    let mut saves_done = 0u32;

    // Home feed browse
    if let Some((hx, hy)) = find_action_button(&xml, HOME_TAB_LABELS) {
        let _ = device.input_tap(hx, hy);
        let _ = env.sleep(1.5, cancelled);
    }
    let _ = plan_store.set_activity(
        &options.account_entry_id,
        &format!("Лента Instagram · день {current_day}"),
        None,
        None,
        None,
    );
    let _ = human_scroll_and_read(&host, ctx, screen_w, screen_h, 2);

    // Reels-first watching loop
    while env.now_secs() < deadline && !cancelled() {
        if let Err(code) = guard_network_strict(
            device,
            env,
            device_id,
            profile.code,
            30,
            options.tg_notify,
            cancelled,
        ) {
            let _ = device.input_key(3);
            let _ = env.sleep(0.6, &|| false);
            let _ = restart_app(&host, ctx, INSTAGRAM_PACKAGE);
            record_step(
                &mut steps,
                &mut result,
                on_step,
                STEP_FEED_REELS,
                false,
                Some(code),
            );
            return result;
        }
        if rule.watch_reels {
            let _ = plan_store.set_activity(
                &options.account_entry_id,
                &format!("Reels · день {current_day}"),
                None,
                None,
                None,
            );
            let cur_xml = dump_ui_xml(device);
            if let Some((rx, ry)) = find_action_button(&cur_xml, REELS_TAB_LABELS) {
                let _ = device.input_tap(rx, ry);
                let _ = env.sleep(1.8, cancelled);
            }
            let reels_in_batch = 2 + rand_u32(3);
            for _ in 0..reels_in_batch {
                if cancelled() || env.now_secs() >= deadline {
                    break;
                }
                // Mix short skips (2-4s) and real watches (9-20s) to feel human.
                let watch_secs = if rand_u32(4) == 0 {
                    2.5 + f64::from(rand_u32(20)) / 10.0
                } else {
                    9.0 + f64::from(rand_u32(110)) / 10.0
                };
                if !env.sleep(
                    watch_secs.min((deadline - env.now_secs()).max(0.5)),
                    cancelled,
                ) {
                    let _ = device.input_key(3);
                    let _ = env.sleep(0.6, &|| false);
                    let _ = restart_app(&host, ctx, INSTAGRAM_PACKAGE);
                    result["status"] = json!("cancelled");
                    return result;
                }
                if likes_done < rule.max_likes_per_wave && rand_u32(3) == 0 {
                    let rxml = dump_ui_xml(device);
                    if let Some((lx, ly)) = find_action_button(&rxml, LIKE_BUTTON_LABELS) {
                        if device.input_tap(lx, ly).is_ok() {
                            likes_done += 1;
                            let _ = env.sleep(0.8, cancelled);
                        }
                    }
                }
                if saves_done < rule.max_saves_per_wave && rand_u32(5) == 0 {
                    let rxml = dump_ui_xml(device);
                    if let Some((sx, sy)) = find_action_button(&rxml, SAVE_BUTTON_LABELS) {
                        if device.input_tap(sx, sy).is_ok() {
                            saves_done += 1;
                            let _ = env.sleep(0.7, cancelled);
                        }
                    }
                }
                let _ = human_scroll_and_read(&host, ctx, screen_w, screen_h, 1);
            }
        } else {
            let _ = human_scroll_and_read(&host, ctx, screen_w, screen_h, 2);
        }

        if rule.visit_explore && env.now_secs() < deadline && !cancelled() {
            let topics = search_topics_for_region(profile.code);
            let query = topics[rand_u32(topics.len() as u32) as usize];
            let _ = plan_store.set_activity(
                &options.account_entry_id,
                &format!("Explore · {query}"),
                None,
                None,
                None,
            );
            let ex_xml = dump_ui_xml(device);
            if let Some((sx, sy)) = find_action_button(&ex_xml, SEARCH_TAB_LABELS) {
                let _ = device.input_tap(sx, sy);
                let _ = env.sleep(1.8, cancelled);
            } else {
                let url = format!(
                    "https://www.instagram.com/explore/tags/{}/",
                    url_encode_query(&query.replace(' ', ""))
                );
                let _ = device.open_url(&url, Some(INSTAGRAM_PACKAGE));
                let _ = env.sleep(2.5, cancelled);
            }
            let _ = human_scroll_and_read(&host, ctx, screen_w, screen_h, 2);
        }
    }
    if cancelled() {
        let _ = device.input_key(3);
        let _ = env.sleep(0.6, &|| false);
        let _ = restart_app(&host, ctx, INSTAGRAM_PACKAGE);
        result["status"] = json!("cancelled");
        return result;
    }
    record_step(
        &mut steps,
        &mut result,
        on_step,
        STEP_FEED_REELS,
        true,
        None,
    );

    // 9. Return to home screen and stop Instagram cleanly (frees RAM, keeps login/cookies).
    let _ = device.input_key(3);
    let _ = env.sleep(0.8, &|| false);
    let _ = restart_app(&host, ctx, INSTAGRAM_PACKAGE);
    record_step(&mut steps, &mut result, on_step, STEP_CLEANUP, true, None);

    // 10. Persist wave progress & next autonomous wave / nighttime sleep
    let existing = plan_store.get(&options.account_entry_id).ok().flatten();
    let target_waves =
        daily_target_waves(&options.account_entry_id, &region_today, current_day, true);
    let cur_waves = existing
        .as_ref()
        .filter(|p| p.waves_date == region_today)
        .map_or(0, |p| p.waves_today)
        + 1;
    let day_done = cur_waves >= target_waves;
    let remaining_waves = target_waves.saturating_sub(cur_waves);
    let (next_utc, is_sleep) =
        next_wave_time_utc_smart(profile, chrono::Utc::now(), day_done, remaining_waves);
    let next_iso = next_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let next_local_hhmm = next_utc
        .with_timezone(&chrono::Local)
        .format("%H:%M")
        .to_string();
    let activity = if day_done && !is_region_nighttime(profile, chrono::Utc::now()) {
        format!("День завершён · завтра в {next_local_hhmm}")
    } else if is_sleep {
        format!("Ночной сон до {next_local_hhmm}")
    } else {
        format!("Пауза отдыха до {next_local_hhmm}")
    };
    let note = format!(
        "Instagram волна {cur_waves}/{target_waves} (день {current_day}, лайков: {likes_done}, сохранений: {saves_done})"
    );
    let saved = plan_store.record_wave_progress(
        &options.account_entry_id,
        device_id,
        profile.code,
        days_goal,
        current_day,
        rule.phase,
        target_waves,
        &next_iso,
        &activity,
        &note,
        "app",
        false,
        options.tg_notify,
        Some(&region_today),
    );
    if let Ok((plan, _)) = saved {
        if plan.status == "completed" {
            notify(&format!(
                "🏁 [{device_id}] Прогрев Instagram ({}) завершён: {}/{} дней!",
                profile.code, days_goal, days_goal
            ));
        }
    }
    result["status"] = json!("succeeded");
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use zeroize::Zeroizing;

    struct FakeIgDevice {
        installed: bool,
        xml: RefCell<String>,
        net_err: Option<&'static str>,
        restarted: Cell<bool>,
        went_home: Cell<bool>,
    }

    impl WarmupDevice for FakeIgDevice {
        fn check_transport(&self) -> Result<(), &'static str> {
            Ok(())
        }
        fn shell(&self, cmd: &str, _timeout_secs: u64) -> Result<String, &'static str> {
            if cmd.contains("am force-stop com.instagram.android") {
                self.restarted.set(true);
            }
            if cmd.contains("dumpsys power") {
                return Ok("mWakefulness=Awake\n".into());
            }
            if cmd.contains("dumpsys battery") {
                return Ok("level: 85\nhealth: 2\n".into());
            }
            if cmd.contains("df -k /data") {
                return Ok("Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/dm-0 15728640 5242880 10485760 33% /data\n".into());
            }
            if cmd.contains("/proc/meminfo") {
                return Ok("MemTotal: 2097152 kB\nMemAvailable: 1048576 kB\n".into());
            }
            if cmd.contains("wm size") {
                return Ok("Physical size: 720x1600".into());
            }
            if cmd.contains("cat /data/local/tmp/window_dump.xml") {
                return Ok(self.xml.borrow().clone());
            }
            Ok(String::new())
        }
        fn write_env(&self, _cmd: &str, _action: &str) -> Result<(), &'static str> {
            Ok(())
        }
        fn input_tap(&self, _x: u32, _y: u32) -> Result<(), &'static str> {
            Ok(())
        }
        fn input_swipe(
            &self,
            _x1: u32,
            _y1: u32,
            _x2: u32,
            _y2: u32,
            _ms: u32,
        ) -> Result<(), &'static str> {
            Ok(())
        }
        fn input_key(&self, key: u32) -> Result<(), &'static str> {
            if key == 3 {
                self.went_home.set(true);
            }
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
            Ok(self.installed)
        }
        fn check_network(&self, _region: &str, max_age_secs: i64) -> Result<(), &'static str> {
            assert!(
                max_age_secs <= 30,
                "expected strict IP check, got {max_age_secs}"
            );
            if let Some(err) = self.net_err {
                Err(err)
            } else {
                Ok(())
            }
        }
    }

    struct FakeIgEnv {
        clock: Cell<f64>,
        notes: RefCell<Vec<String>>,
    }

    impl WarmupEnv for FakeIgEnv {
        fn load_account(&self, _id: &str) -> Result<AccountCredentials, &'static str> {
            Ok(AccountCredentials {
                login: Zeroizing::new("ig_user_de".into()),
                password: Zeroizing::new("pw".into()),
                totp_secret: Some(Zeroizing::new("JBSWY3DPEHPK3PXP".into())),
            })
        }
        fn notify(&self, msg: &str) {
            self.notes.borrow_mut().push(msg.to_owned());
        }
        fn sleep(&self, seconds: f64, cancelled: &dyn Fn() -> bool) -> bool {
            if cancelled() {
                return false;
            }
            self.clock.set(self.clock.get() + seconds);
            true
        }
        fn now_secs(&self) -> f64 {
            self.clock.get()
        }
    }

    #[test]
    fn instagram_warmup_runs_wave_restarts_app_and_keeps_tg_quiet() {
        let dir = tempfile::tempdir().unwrap();
        let store = PlanStore::new(dir.path().join("instagram_warmup_plans.json"));
        let dev = FakeIgDevice {
            installed: true,
            xml: RefCell::new(
                r#"<hierarchy><node text="Reels" bounds="[100,1500][200,1580]" /></hierarchy>"#
                    .into(),
            ),
            net_err: None,
            restarted: Cell::new(false),
            went_home: Cell::new(false),
        };
        let env = FakeIgEnv {
            clock: Cell::new(0.0),
            notes: RefCell::new(Vec::new()),
        };
        let opts = IgWarmupOptions {
            account_entry_id: "0123456789abcdef0123456789abcdef".into(),
            region: "DE".into(),
            target_days: 7,
            wave_minutes: Some(1),
            run_mode: "continuous".into(),
            force_session: true,
            tg_notify: true,
        };
        let res = run("DEV_IG", &opts, &dev, &env, &store, &|| false, &mut |_| {});
        assert_eq!(res["status"], "succeeded", "res={res}");
        assert!(dev.went_home.get(), "should press HOME before closing app");
        assert!(dev.restarted.get(), "should soft-restart app to free RAM");
        assert!(
            env.notes.borrow().is_empty(),
            "routine wave should stay quiet in TG"
        );
        let saved = store.get(&opts.account_entry_id).unwrap().unwrap();
        assert_eq!(saved.waves_today, 1);
        assert_eq!(saved.run_mode, "continuous");
    }

    #[test]
    fn instagram_day_rules_ramp_likes_and_saves_safely() {
        assert_eq!(ig_day_rule(1).max_likes_per_wave, 0);
        assert_eq!(ig_day_rule(2).max_saves_per_wave, 0);
        assert_eq!(ig_day_rule(3).max_likes_per_wave, 3);
        assert_eq!(ig_day_rule(3).max_saves_per_wave, 1);
        assert_eq!(ig_day_rule(7).max_likes_per_wave, 5);
        assert_eq!(ig_day_rule(7).max_saves_per_wave, 2);
        assert_eq!(ig_day_rule(20).max_likes_per_wave, 7);
        assert_eq!(ig_day_rule(20).max_saves_per_wave, 3);
    }

    #[test]
    fn instagram_warmup_stops_on_missing_app_network_mismatch_or_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let store = PlanStore::new(dir.path().join("instagram_warmup_plans.json"));
        let env = FakeIgEnv {
            clock: Cell::new(0.0),
            notes: RefCell::new(Vec::new()),
        };
        let opts = IgWarmupOptions {
            account_entry_id: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            region: "DE".into(),
            force_session: true,
            ..Default::default()
        };

        let no_app = FakeIgDevice {
            installed: false,
            xml: RefCell::new(String::new()),
            net_err: None,
            restarted: Cell::new(false),
            went_home: Cell::new(false),
        };
        assert_eq!(
            run("DEV", &opts, &no_app, &env, &store, &|| false, &mut |_| {})["code"],
            APP_NOT_INSTALLED
        );

        let bad_net = FakeIgDevice {
            installed: true,
            xml: RefCell::new(String::new()),
            net_err: Some(NETWORK_COUNTRY_MISMATCH),
            restarted: Cell::new(false),
            went_home: Cell::new(false),
        };
        assert_eq!(
            run("DEV", &opts, &bad_net, &env, &store, &|| false, &mut |_| {})["code"],
            NETWORK_COUNTRY_MISMATCH
        );

        let checkpoint = FakeIgDevice {
            installed: true,
            xml: RefCell::new(
                r#"<hierarchy><node text="Help us confirm you own this account" /></hierarchy>"#
                    .into(),
            ),
            net_err: None,
            restarted: Cell::new(false),
            went_home: Cell::new(false),
        };
        let res = run(
            "DEV",
            &opts,
            &checkpoint,
            &env,
            &store,
            &|| false,
            &mut |_| {},
        );
        assert_eq!(res["code"], IG_CHECKPOINT_REQUIRED);
        assert!(store.get(&opts.account_entry_id).unwrap().unwrap().paused);
    }

    #[test]
    fn guard_network_strict_retries_transient_and_stops_on_vpn_off() {
        use std::collections::VecDeque;

        struct SeqNetDevice {
            responses: RefCell<VecDeque<Result<(), &'static str>>>,
            calls: Cell<u32>,
        }
        impl WarmupDevice for SeqNetDevice {
            fn check_transport(&self) -> Result<(), &'static str> {
                Ok(())
            }
            fn shell(&self, _cmd: &str, _timeout_secs: u64) -> Result<String, &'static str> {
                Ok(String::new())
            }
            fn write_env(&self, _cmd: &str, _action: &str) -> Result<(), &'static str> {
                Ok(())
            }
            fn input_tap(&self, _x: u32, _y: u32) -> Result<(), &'static str> {
                Ok(())
            }
            fn input_swipe(
                &self,
                _x1: u32,
                _y1: u32,
                _x2: u32,
                _y2: u32,
                _ms: u32,
            ) -> Result<(), &'static str> {
                Ok(())
            }
            fn input_text(&self, _text: &str) -> Result<(), &'static str> {
                Ok(())
            }
            fn input_key(&self, _key: u32) -> Result<(), &'static str> {
                Ok(())
            }
            fn open_url(&self, _url: &str, _pkg: Option<&str>) -> Result<(), &'static str> {
                Ok(())
            }
            fn launch_app(&self, _pkg: &str) -> Result<(), &'static str> {
                Ok(())
            }
            fn package_installed(&self, _pkg: &str) -> Result<bool, &'static str> {
                Ok(true)
            }
            fn check_network(&self, _region: &str, _max_age_secs: i64) -> Result<(), &'static str> {
                self.calls.set(self.calls.get() + 1);
                self.responses.borrow_mut().pop_front().unwrap_or(Ok(()))
            }
        }

        struct RecEnv {
            sleeps: RefCell<Vec<f64>>,
            notes: RefCell<Vec<String>>,
        }
        impl WarmupEnv for RecEnv {
            fn load_account(&self, _id: &str) -> Result<AccountCredentials, &'static str> {
                Err("UNUSED")
            }
            fn notify(&self, message: &str) {
                self.notes.borrow_mut().push(message.to_owned());
            }
            fn sleep(&self, seconds: f64, _cancelled: &dyn Fn() -> bool) -> bool {
                self.sleeps.borrow_mut().push(seconds);
                true
            }
            fn now_secs(&self) -> f64 {
                0.0
            }
        }

        // Recovers on attempt 3 after NETWORK_UNVERIFIED + IP_PROBE_EMPTY without alerting.
        let dev = SeqNetDevice {
            responses: RefCell::new(VecDeque::from([
                Err("NETWORK_UNVERIFIED"),
                Err("IP_PROBE_EMPTY"),
                Ok(()),
            ])),
            calls: Cell::new(0),
        };
        let env = RecEnv {
            sleeps: RefCell::new(Vec::new()),
            notes: RefCell::new(Vec::new()),
        };
        assert_eq!(
            guard_network_strict(&dev, &env, "DEV", "DE", 30, true, &|| false),
            Ok(())
        );
        assert_eq!(dev.calls.get(), 3);
        assert_eq!(*env.sleeps.borrow(), vec![15.0, 15.0]);
        assert!(env.notes.borrow().is_empty());

        // Stops immediately on VPN_OFF with 0 sleeps and clear alert.
        let vpn_off = SeqNetDevice {
            responses: RefCell::new(VecDeque::from([Err("VPN_OFF"), Ok(())])),
            calls: Cell::new(0),
        };
        let env2 = RecEnv {
            sleeps: RefCell::new(Vec::new()),
            notes: RefCell::new(Vec::new()),
        };
        assert_eq!(
            guard_network_strict(&vpn_off, &env2, "DEV", "DE", 30, true, &|| false),
            Err("VPN_OFF")
        );
        assert_eq!(vpn_off.calls.get(), 1);
        assert!(env2.sleeps.borrow().is_empty());
        assert_eq!(env2.notes.borrow().len(), 1);
        assert!(env2.notes.borrow()[0].contains("VPN_OFF"));
    }
}
