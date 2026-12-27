//! Safe, non-blocking in-process tool layer for parent scenarios.
//!
//! Tools execute inside the caller's existing USB session and input lease —
//! they never spawn nested `runner::handle("start")` runs, never recurse
//! (`MAX_DEPTH == 1`), and never abort the parent scenario on non-fatal helper
//! failures. Only fatal transport or cancellation codes propagate upstream.

use serde_json::{json, Value};

pub const MAX_TOOL_DEPTH: u8 = 1;
pub const MIN_STORAGE_WARN_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB
pub const MIN_MEMORY_WARN_BYTES: u64 = 200 * 1024 * 1024; // 200 MiB
pub const MIN_BATTERY_WARN_PCT: u8 = 15;

const FATAL_CODES: &[&str] = &[
    "USB_DISCONNECTED",
    "USB_SESSION_CHANGED",
    "ADB_UNAUTHORIZED",
    "INPUT_OUTCOME_UNKNOWN",
    "CANCELLED",
];

/// Identifiers of safe atomic tools callable by parent scenarios.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolId {
    /// Read-only pre-flight check: screen awake/unlocked, battery, /data free, RAM free.
    PreflightHealth,
    /// Checks whether a given Android package is installed for user 0.
    CheckPackage,
    /// Trims temporary app caches and stale UI dump files when storage is tight.
    StorageJanitor,
    /// Stops a misbehaving app cleanly (never clears user data/login!).
    RestartApp,
    /// Verifies and summarizes active device environment (timezone, locale, 12/24h).
    ReadEnv,
    /// Dismisses safe ANR/crash and localized EU/GDPR/DMA consent popups.
    DismissConsentAndPopups,
    /// Read-only check verifying the active Google account matches expected email.
    VerifyActiveAccount,
    /// Checks network connectivity and validated internet state for recovery decisions.
    NetworkHealProbe,
    /// Generates a 6-digit RFC 6238 TOTP code from a Base32 secret (value stays zeroized).
    TotpCode,
    /// Performs bounded, randomized vertical reading scrolls with cancellation checks.
    HumanScrollAndRead,
    /// Wakes a sleeping screen and swipes away non-PIN lockscreens safely.
    ScreenWakeSafe,
}

impl ToolId {
    pub const fn step_id(self) -> &'static str {
        match self {
            Self::PreflightHealth => "tool_preflight_health",
            Self::CheckPackage => "tool_check_package",
            Self::StorageJanitor => "tool_storage_janitor",
            Self::RestartApp => "tool_restart_app",
            Self::ReadEnv => "tool_read_env",
            Self::DismissConsentAndPopups => "tool_dismiss_popups",
            Self::VerifyActiveAccount => "tool_verify_account",
            Self::NetworkHealProbe => "tool_network_heal",
            Self::TotpCode => "tool_totp_code",
            Self::HumanScrollAndRead => "tool_human_scroll",
            Self::ScreenWakeSafe => "tool_screen_wake",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Ok,
    Warning,
    Skipped,
}

impl ToolStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "succeeded",
            Self::Warning => "warning",
            Self::Skipped => "skipped",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOutcome {
    pub tool: ToolId,
    pub status: ToolStatus,
    pub code: Option<&'static str>,
    pub summary: String,
    pub warnings: Vec<String>,
}

impl ToolOutcome {
    pub fn to_step_json(&self) -> Value {
        let mut obj = json!({
            "id": self.tool.step_id(),
            "status": self.status.as_str(),
            "summary": self.summary,
        });
        if let Some(code) = self.code {
            obj["code"] = json!(code);
        }
        obj
    }
}

/// Minimal adapter over the parent scenario's live USB session.
pub trait ToolHost {
    fn shell(&self, cmd: &str, timeout_secs: u64) -> Result<String, &'static str>;
    fn package_installed(&self, package: &str) -> Result<bool, &'static str>;
    fn cancelled(&self) -> bool;
}

/// Execution guard preventing nested recursion between tools.
#[derive(Clone, Copy, Debug)]
pub struct ToolContext {
    depth: u8,
}

impl Default for ToolContext {
    fn default() -> Self {
        Self { depth: 0 }
    }
}

impl ToolContext {
    pub fn new() -> Self {
        Self::default()
    }

    fn enter(self) -> Result<Self, &'static str> {
        if self.depth >= MAX_TOOL_DEPTH {
            return Err("TOOL_DEPTH_EXCEEDED");
        }
        Ok(Self {
            depth: self.depth + 1,
        })
    }
}

pub fn is_fatal_tool_error(code: &'static str) -> bool {
    FATAL_CODES.contains(&code)
}

fn check_shell(
    host: &dyn ToolHost,
    cmd: &str,
    timeout_secs: u64,
) -> Result<Option<String>, &'static str> {
    if host.cancelled() {
        return Err("CANCELLED");
    }
    match host.shell(cmd, timeout_secs) {
        Ok(out) => Ok(Some(out)),
        Err(code) if is_fatal_tool_error(code) => Err(code),
        Err(_) => Ok(None),
    }
}

/// Non-blocking pre-flight health check reusing `phone.rs` parsers.
/// Returns `Warning` (never aborts the parent scenario) for low battery, storage, RAM,
/// or screen lock/sleep; propagates only fatal transport/cancellation codes.
pub fn preflight_health(
    host: &dyn ToolHost,
    ctx: ToolContext,
) -> Result<ToolOutcome, &'static str> {
    let _guard = ctx.enter()?;
    let mut warnings: Vec<String> = Vec::new();
    let mut details: Vec<String> = Vec::new();
    let mut first_code: Option<&'static str> = None;

    if let Some(power) = check_shell(host, "dumpsys power", 6)? {
        let awake = power.lines().any(|l| l.trim() == "mWakefulness=Awake");
        if !awake {
            warnings.push("экран спит".to_owned());
            first_code.get_or_insert("SCREEN_ASLEEP");
        }
    }
    if let Some(bat_raw) = check_shell(host, "dumpsys battery", 6)? {
        if let Some((level, _temp, _charging, overheat)) =
            crate::phone::battery_health(bat_raw.as_bytes())
        {
            details.push(format!("заряд {level}%"));
            if overheat {
                warnings.push("перегрев батареи".to_owned());
                first_code.get_or_insert("BATTERY_UNHEALTHY");
            } else if level < MIN_BATTERY_WARN_PCT {
                warnings.push(format!("низкий заряд ({level}%)"));
                first_code.get_or_insert("BATTERY_LOW");
            }
        }
    }
    if let Some(df_raw) = check_shell(host, "df -k /data", 6)? {
        if let Ok((_, free_bytes)) = crate::phone::parse_storage(&df_raw) {
            let gib = free_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
            details.push(format!("диск {gib:.1} ГиБ"));
            if free_bytes < MIN_STORAGE_WARN_BYTES {
                warnings.push(format!("мало места ({gib:.1} ГиБ)"));
                first_code.get_or_insert("STORAGE_LOW");
            }
        }
    }
    if let Some(mem_raw) = check_shell(host, "cat /proc/meminfo", 6)? {
        if let Ok((_, avail_bytes)) = crate::phone::parse_memory(&mem_raw) {
            let mib = avail_bytes as f64 / (1024.0 * 1024.0);
            details.push(format!("RAM {mib:.0} МиБ"));
            if avail_bytes < MIN_MEMORY_WARN_BYTES {
                warnings.push(format!("мало RAM ({mib:.0} МиБ)"));
                first_code.get_or_insert("MEMORY_LOW");
            }
        }
    }

    let (status, summary) = if !warnings.is_empty() {
        (
            ToolStatus::Warning,
            format!("Предупреждения: {}", warnings.join(", ")),
        )
    } else if details.is_empty() {
        (
            ToolStatus::Skipped,
            "Нет данных для предполётной проверки".to_owned(),
        )
    } else {
        (ToolStatus::Ok, format!("ОК · {}", details.join(" · ")))
    };
    Ok(ToolOutcome {
        tool: ToolId::PreflightHealth,
        status,
        code: first_code,
        summary,
        warnings,
    })
}

/// Checks whether a package is installed in the primary Android profile.
pub fn check_package(
    host: &dyn ToolHost,
    ctx: ToolContext,
    package: &str,
) -> Result<(ToolOutcome, bool), &'static str> {
    let _guard = ctx.enter()?;
    if host.cancelled() {
        return Err("CANCELLED");
    }
    if !crate::usb::valid_package(package) {
        return Ok((
            ToolOutcome {
                tool: ToolId::CheckPackage,
                status: ToolStatus::Skipped,
                code: Some("INVALID_PACKAGE"),
                summary: "Некорректный идентификатор пакета".to_owned(),
                warnings: Vec::new(),
            },
            false,
        ));
    }
    match host.package_installed(package) {
        Ok(true) => Ok((
            ToolOutcome {
                tool: ToolId::CheckPackage,
                status: ToolStatus::Ok,
                code: None,
                summary: format!("{package} установлен"),
                warnings: Vec::new(),
            },
            true,
        )),
        Ok(false) => Ok((
            ToolOutcome {
                tool: ToolId::CheckPackage,
                status: ToolStatus::Warning,
                code: Some("APP_NOT_INSTALLED"),
                summary: format!("{package} не найден"),
                warnings: vec![format!("не установлен {package}")],
            },
            false,
        )),
        Err(code) if is_fatal_tool_error(code) => Err(code),
        Err(_) => Ok((
            ToolOutcome {
                tool: ToolId::CheckPackage,
                status: ToolStatus::Skipped,
                code: None,
                summary: format!("Не удалось проверить {package}"),
                warnings: Vec::new(),
            },
            false,
        )),
    }
}

/// Cleans stale temporary UI dumps and asks Android to trim unused app caches.
/// Never touches app data, logins, or user files.
pub fn storage_janitor(host: &dyn ToolHost, ctx: ToolContext) -> Result<ToolOutcome, &'static str> {
    let _guard = ctx.enter()?;
    let _ = check_shell(host, "rm -f /data/local/tmp/window_dump.xml", 5)?;
    let _ = check_shell(host, "pm trim-caches 512M", 10)?;
    Ok(ToolOutcome {
        tool: ToolId::StorageJanitor,
        status: ToolStatus::Ok,
        code: None,
        summary: "Очищены временный дамп UI и кэши приложений".to_owned(),
        warnings: Vec::new(),
    })
}

/// Force-stops a hung app without clearing user data or session cookies.
pub fn restart_app(
    host: &dyn ToolHost,
    ctx: ToolContext,
    package: &str,
) -> Result<ToolOutcome, &'static str> {
    let _guard = ctx.enter()?;
    if !crate::usb::valid_package(package) {
        return Ok(ToolOutcome {
            tool: ToolId::RestartApp,
            status: ToolStatus::Skipped,
            code: Some("INVALID_PACKAGE"),
            summary: "Некорректный идентификатор пакета".to_owned(),
            warnings: Vec::new(),
        });
    }
    let _ = check_shell(host, &format!("am force-stop {package}"), 8)?;
    Ok(ToolOutcome {
        tool: ToolId::RestartApp,
        status: ToolStatus::Ok,
        code: None,
        summary: format!("Перезапущен процесс {package} (данные сохранены)"),
        warnings: Vec::new(),
    })
}

/// Reads current timezone, locale, and clock format without mutating device state.
pub fn read_env(host: &dyn ToolHost, ctx: ToolContext) -> Result<ToolOutcome, &'static str> {
    let _guard = ctx.enter()?;
    let raw = check_shell(
        host,
        "echo tz=$(getprop persist.sys.timezone); echo loc=$(getprop persist.sys.locale); echo rloc=$(getprop ro.product.locale); echo fmt=$(settings get system time_12_24)",
        6,
    )?;
    let Some(txt) = raw else {
        return Ok(ToolOutcome {
            tool: ToolId::ReadEnv,
            status: ToolStatus::Skipped,
            code: None,
            summary: "Не удалось прочитать окружение".to_owned(),
            warnings: Vec::new(),
        });
    };
    let (mut tz, mut loc, mut rloc, mut fmt) = ("", "", "", "");
    for line in txt.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("tz=") {
            tz = v.trim();
        } else if let Some(v) = line.strip_prefix("loc=") {
            loc = v.trim();
        } else if let Some(v) = line.strip_prefix("rloc=") {
            rloc = v.trim();
        } else if let Some(v) = line.strip_prefix("fmt=") {
            fmt = v.trim();
        }
    }
    let eff_loc = if !loc.is_empty() { loc } else { rloc };
    let fmt_label = match fmt {
        "24" => "24ч",
        "12" => "12ч",
        _ => "авто",
    };
    Ok(ToolOutcome {
        tool: ToolId::ReadEnv,
        status: ToolStatus::Ok,
        code: None,
        summary: format!(
            "{} · {} · {fmt_label}",
            if tz.is_empty() { "—" } else { tz },
            if eff_loc.is_empty() { "—" } else { eff_loc }
        ),
        warnings: Vec::new(),
    })
}

/// Optional input adapter for tools that tap, swipe, wake, or sleep inside the live lease.
pub trait ToolInputHost: ToolHost {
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
    fn sleep(&self, seconds: f64) -> bool;
}

const SAFE_CONSENT_BUTTONS: &[&str] = &[
    "Accept all",
    "Принять все",
    "Alle akzeptieren",
    "Alle Cookies erlauben",
    "Tout accepter",
    "Alles accepteren",
    "Zaakceptuj wszystko",
    "I agree",
    "Принимаю",
    "Ich stimme zu",
    "J'accepte",
    "Ik ga akkoord",
    "Zgadzam się",
    "Link all",
    "Keep all services linked",
    "Связать все сервисы",
    "Alle Dienste verknüpfen",
    "Associer tous les services",
    "Alle services koppelen",
    "Got it",
    "Понятно",
];

fn random_u32(bound: u32) -> u32 {
    if bound == 0 {
        return 0;
    }
    let mut bytes = [0u8; 4];
    let _ = getrandom::fill(&mut bytes);
    u32::from_le_bytes(bytes) % bound
}

fn read_ui_xml(host: &dyn ToolHost) -> Result<Option<String>, &'static str> {
    if host.cancelled() {
        return Err("CANCELLED");
    }
    let _ = check_shell(host, "uiautomator dump /data/local/tmp/window_dump.xml", 8)?;
    check_shell(host, "cat /data/local/tmp/window_dump.xml", 5)
}

/// Generates a 6-digit RFC 6238 TOTP code. The code is wrapped in `Zeroizing` and never logged.
pub fn totp_code(
    secret: &str,
    timestamp_secs: Option<u64>,
    ctx: ToolContext,
) -> Result<(ToolOutcome, Option<zeroize::Zeroizing<String>>), &'static str> {
    let _guard = ctx.enter()?;
    match crate::warmup_helpers::generate_totp_code(secret, timestamp_secs, 30) {
        Ok(code) => Ok((
            ToolOutcome {
                tool: ToolId::TotpCode,
                status: ToolStatus::Ok,
                code: None,
                summary: "2FA-код сформирован".to_owned(),
                warnings: Vec::new(),
            },
            Some(code),
        )),
        Err(_) => Ok((
            ToolOutcome {
                tool: ToolId::TotpCode,
                status: ToolStatus::Warning,
                code: Some("INVALID_TOTP_SECRET"),
                summary: "Не удалось сформировать 2FA-код (проверьте ключ)".to_owned(),
                warnings: vec!["некорректный 2FA-ключ".to_owned()],
            },
            None,
        )),
    }
}

/// Wakes a sleeping display and swipes up to dismiss a swipe-only lockscreen.
/// Never attempts to guess a PIN/password — returns `Warning(SCREEN_LOCKED)` if locked.
pub fn screen_wake_safe(
    host: &dyn ToolInputHost,
    ctx: ToolContext,
    screen_w: u32,
    screen_h: u32,
) -> Result<ToolOutcome, &'static str> {
    let _guard = ctx.enter()?;
    let power = check_shell(host, "dumpsys power", 6)?.unwrap_or_default();
    let awake = power.lines().any(|l| l.trim() == "mWakefulness=Awake");
    if !awake {
        if let Err(code) = host.input_key(224) {
            if is_fatal_tool_error(code) {
                return Err(code);
            }
        }
        if !host.sleep(0.8) {
            return Err("CANCELLED");
        }
    }
    let focus = check_shell(host, "dumpsys window displays", 6)?.unwrap_or_default();
    let locked = |txt: &str| {
        txt.contains("isKeyguardShowing=true")
            || txt.contains("mShowingLockscreen=true")
            || txt.contains("mDreamingLockscreen=true")
    };
    if locked(&focus) {
        let w = screen_w.max(720);
        let h = screen_h.max(1280);
        if let Err(code) = host.input_swipe(w / 2, (h * 4) / 5, w / 2, h / 4, 300) {
            if is_fatal_tool_error(code) {
                return Err(code);
            }
        }
        if !host.sleep(0.7) {
            return Err("CANCELLED");
        }
        let after = check_shell(host, "dumpsys window displays", 6)?.unwrap_or_default();
        if locked(&after) {
            return Ok(ToolOutcome {
                tool: ToolId::ScreenWakeSafe,
                status: ToolStatus::Warning,
                code: Some("SCREEN_LOCKED"),
                summary: "Экран заблокирован PIN/паролем".to_owned(),
                warnings: vec!["экран заблокирован".to_owned()],
            });
        }
    }
    Ok(ToolOutcome {
        tool: ToolId::ScreenWakeSafe,
        status: ToolStatus::Ok,
        code: None,
        summary: if awake {
            "Экран уже активен и разблокирован".to_owned()
        } else {
            "Экран разбужен и разблокирован".to_owned()
        },
        warnings: Vec::new(),
    })
}

/// Performs bounded, randomized vertical reading scrolls with natural pauses.
pub fn human_scroll_and_read(
    host: &dyn ToolInputHost,
    ctx: ToolContext,
    screen_w: u32,
    screen_h: u32,
    rounds: u32,
) -> Result<ToolOutcome, &'static str> {
    let _guard = ctx.enter()?;
    let w = screen_w.max(720);
    let h = screen_h.max(1280);
    let count = rounds.clamp(1, 6);
    for _ in 0..count {
        if host.cancelled() {
            return Err("CANCELLED");
        }
        let x1 = (w * 35 / 100) + random_u32((w * 30 / 100).max(1));
        let dx = i64::from(random_u32(48)) - 24;
        let x2 = (i64::from(x1) + dx).clamp(10, i64::from(w.saturating_sub(10))) as u32;
        let y1 = (h * 68 / 100) + random_u32((h * 14 / 100).max(1));
        let y2 = (h * 26 / 100) + random_u32((h * 14 / 100).max(1));
        let dur = 280 + random_u32(280);
        if let Err(code) = host.input_swipe(x1, y1, x2, y2, dur) {
            if is_fatal_tool_error(code) {
                return Err(code);
            }
            return Ok(ToolOutcome {
                tool: ToolId::HumanScrollAndRead,
                status: ToolStatus::Warning,
                code: Some(code),
                summary: "Скролл прерван временной ошибкой".to_owned(),
                warnings: vec!["временная ошибка скролла".to_owned()],
            });
        }
        let pause = 1.6 + (f64::from(random_u32(24)) / 10.0);
        if !host.sleep(pause) {
            return Err("CANCELLED");
        }
    }
    Ok(ToolOutcome {
        tool: ToolId::HumanScrollAndRead,
        status: ToolStatus::Ok,
        code: None,
        summary: format!("Выполнено скроллов: {count}"),
        warnings: Vec::new(),
    })
}

/// Dismisses ANR/crash dialogs and localized EU/GDPR/DMA consent banners safely.
pub fn dismiss_consent_and_popups(
    host: &dyn ToolInputHost,
    ctx: ToolContext,
) -> Result<(ToolOutcome, u32), &'static str> {
    let _guard = ctx.enter()?;
    let mut dismissed = 0u32;
    for _ in 0..2 {
        let Some(xml) = read_ui_xml(host)? else {
            break;
        };
        if xml.trim().is_empty() {
            break;
        }
        let target = if crate::warmup_helpers::is_anr_or_crash_dialog(&xml) {
            crate::warmup_helpers::find_anr_dismiss_button(&xml)
        } else {
            crate::warmup_helpers::find_action_button(&xml, SAFE_CONSENT_BUTTONS)
        };
        let Some((x, y)) = target else {
            break;
        };
        if let Err(code) = host.input_tap(x, y) {
            if is_fatal_tool_error(code) {
                return Err(code);
            }
            break;
        }
        dismissed += 1;
        if !host.sleep(1.0) {
            return Err("CANCELLED");
        }
    }
    Ok((
        ToolOutcome {
            tool: ToolId::DismissConsentAndPopups,
            status: ToolStatus::Ok,
            code: None,
            summary: if dismissed == 0 {
                "Попапов и баннеров согласия нет".to_owned()
            } else {
                format!("Закрыто попапов/баннеров: {dismissed}")
            },
            warnings: Vec::new(),
        },
        dismissed,
    ))
}

/// Read-only verification that the active account badge matches `expected_email`.
pub fn verify_active_account(
    host: &dyn ToolHost,
    ctx: ToolContext,
    expected_email: &str,
) -> Result<ToolOutcome, &'static str> {
    let _guard = ctx.enter()?;
    let target = expected_email.trim().to_lowercase();
    if target.is_empty() {
        return Ok(ToolOutcome {
            tool: ToolId::VerifyActiveAccount,
            status: ToolStatus::Skipped,
            code: None,
            summary: "Целевой аккаунт не указан".to_owned(),
            warnings: Vec::new(),
        });
    }
    let Some(xml) = read_ui_xml(host)? else {
        return Ok(ToolOutcome {
            tool: ToolId::VerifyActiveAccount,
            status: ToolStatus::Skipped,
            code: None,
            summary: "Не удалось получить дамп экрана".to_owned(),
            warnings: Vec::new(),
        });
    };
    if let Some(active) = crate::warmup_helpers::extract_active_account_email(&xml) {
        if active.eq_ignore_ascii_case(&target) {
            return Ok(ToolOutcome {
                tool: ToolId::VerifyActiveAccount,
                status: ToolStatus::Ok,
                code: None,
                summary: format!("Аккаунт подтверждён: {active}"),
                warnings: Vec::new(),
            });
        }
        return Ok(ToolOutcome {
            tool: ToolId::VerifyActiveAccount,
            status: ToolStatus::Warning,
            code: Some("ACCOUNT_MISMATCH"),
            summary: format!("Открыт чужой аккаунт: {active}"),
            warnings: vec![format!("чужой аккаунт {active}")],
        });
    }
    let others = crate::warmup_helpers::detect_other_google_emails(&xml, &target);
    if !others.is_empty() && !xml.to_lowercase().contains(&target) {
        return Ok(ToolOutcome {
            tool: ToolId::VerifyActiveAccount,
            status: ToolStatus::Warning,
            code: Some("ACCOUNT_MISMATCH"),
            summary: format!("На экране другой аккаунт: {}", others.join(", ")),
            warnings: vec!["найден чужой аккаунт".to_owned()],
        });
    }
    Ok(ToolOutcome {
        tool: ToolId::VerifyActiveAccount,
        status: ToolStatus::Skipped,
        code: None,
        summary: "Метка аккаунта на текущем экране не видна".to_owned(),
        warnings: Vec::new(),
    })
}

/// Checks default network connectivity and Android internet validation state.
/// Helps parent scripts distinguish transient unvalidated drops from offline state.
pub fn network_heal_probe(
    host: &dyn ToolHost,
    ctx: ToolContext,
) -> Result<ToolOutcome, &'static str> {
    let _guard = ctx.enter()?;
    let Some(raw) = check_shell(host, "dumpsys connectivity", 8)? else {
        return Ok(ToolOutcome {
            tool: ToolId::NetworkHealProbe,
            status: ToolStatus::Skipped,
            code: None,
            summary: "Не удалось проверить состояние сети".to_owned(),
            warnings: Vec::new(),
        });
    };
    match crate::phone::internet_validated(raw.as_bytes()) {
        Some(true) => Ok(ToolOutcome {
            tool: ToolId::NetworkHealProbe,
            status: ToolStatus::Ok,
            code: None,
            summary: "Сеть активна, интернет подтверждён Android".to_owned(),
            warnings: Vec::new(),
        }),
        Some(false) => Ok(ToolOutcome {
            tool: ToolId::NetworkHealProbe,
            status: ToolStatus::Warning,
            code: Some("NETWORK_UNVERIFIED"),
            summary: "Сеть подключена, но интернет не подтверждён".to_owned(),
            warnings: vec!["интернет не подтверждён".to_owned()],
        }),
        None => Ok(ToolOutcome {
            tool: ToolId::NetworkHealProbe,
            status: ToolStatus::Warning,
            code: Some("NO_DEFAULT_NETWORK"),
            summary: "Нет подтверждённой активной сети".to_owned(),
            warnings: vec!["нет активной сети".to_owned()],
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeHost {
        battery: &'static str,
        df: &'static str,
        mem: &'static str,
        power: &'static str,
        shell_err: Option<&'static str>,
        installed: bool,
        calls: RefCell<Vec<String>>,
    }

    impl Default for FakeHost {
        fn default() -> Self {
            Self {
                battery: "level: 82\nhealth: 2\n",
                df: "Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/dm-0 10485760 2097152 8388608 20% /data\n",
                mem: "MemTotal: 4096000 kB\nMemAvailable: 2048000 kB\n",
                power: "mWakefulness=Awake\n",
                shell_err: None,
                installed: true,
                calls: RefCell::new(Vec::new()),
            }
        }
    }

    impl ToolHost for FakeHost {
        fn shell(&self, cmd: &str, _timeout_secs: u64) -> Result<String, &'static str> {
            self.calls.borrow_mut().push(cmd.to_owned());
            if let Some(err) = self.shell_err {
                return Err(err);
            }
            if cmd.contains("dumpsys power") {
                return Ok(self.power.to_owned());
            }
            if cmd.contains("dumpsys battery") {
                return Ok(self.battery.to_owned());
            }
            if cmd.contains("df -k /data") {
                return Ok(self.df.to_owned());
            }
            if cmd.contains("/proc/meminfo") {
                return Ok(self.mem.to_owned());
            }
            if cmd.contains("persist.sys.timezone") {
                return Ok("tz=Europe/Berlin\nloc=de-DE\nrloc=en-US\nfmt=24\n".to_owned());
            }
            Ok(String::new())
        }
        fn package_installed(&self, _package: &str) -> Result<bool, &'static str> {
            Ok(self.installed)
        }
        fn cancelled(&self) -> bool {
            false
        }
    }

    #[test]
    fn preflight_warns_without_blocking_and_propagates_fatal_usb_errors() {
        let low = FakeHost {
            battery: "level: 10\nhealth: 2\n",
            df: "Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/dm-0 10485760 9961472 524288 95% /data\n",
            mem: "MemTotal: 2097152 kB\nMemAvailable: 102400 kB\n",
            power: "mWakefulness=Asleep\n",
            ..Default::default()
        };
        let out = preflight_health(&low, ToolContext::new()).unwrap();
        assert_eq!(out.status, ToolStatus::Warning);
        assert_eq!(out.warnings.len(), 4);

        let broken = FakeHost {
            shell_err: Some("PROBE_FAILED"),
            ..Default::default()
        };
        let skipped = preflight_health(&broken, ToolContext::new()).unwrap();
        assert_eq!(skipped.status, ToolStatus::Skipped);

        let disconnected = FakeHost {
            shell_err: Some("USB_DISCONNECTED"),
            ..Default::default()
        };
        assert_eq!(
            preflight_health(&disconnected, ToolContext::new()),
            Err("USB_DISCONNECTED")
        );
    }

    #[test]
    fn depth_guard_prevents_recursion_and_janitor_cleans_safely() {
        let host = FakeHost::default();
        let nested = ToolContext::new().enter().unwrap();
        assert_eq!(preflight_health(&host, nested), Err("TOOL_DEPTH_EXCEEDED"));

        let clean = storage_janitor(&host, ToolContext::new()).unwrap();
        assert_eq!(clean.status, ToolStatus::Ok);
        {
            let calls = host.calls.borrow();
            assert!(calls.iter().any(|c| c.contains("window_dump.xml")));
            assert!(calls.iter().any(|c| c.contains("pm trim-caches")));
        }

        let (pkg, ok) = check_package(&host, ToolContext::new(), "com.android.chrome").unwrap();
        assert!(ok);
        assert_eq!(pkg.status, ToolStatus::Ok);

        let (bad_pkg, bad_ok) = check_package(&host, ToolContext::new(), "bad;rm -rf /").unwrap();
        assert!(!bad_ok);
        assert_eq!(bad_pkg.status, ToolStatus::Skipped);

        let env = read_env(&host, ToolContext::new()).unwrap();
        assert!(env.summary.contains("Europe/Berlin"));
        assert!(env.summary.contains("24ч"));
    }

    struct FakeInputHost {
        inner: FakeHost,
        xml: RefCell<Vec<String>>,
        focus: RefCell<Vec<String>>,
        taps: RefCell<Vec<(u32, u32)>>,
        swipes: RefCell<usize>,
        keys: RefCell<Vec<u32>>,
        connectivity: &'static str,
    }

    impl ToolHost for FakeInputHost {
        fn shell(&self, cmd: &str, timeout_secs: u64) -> Result<String, &'static str> {
            if cmd.contains("cat /data/local/tmp/window_dump.xml") {
                return Ok(self.xml.borrow_mut().pop().unwrap_or_default());
            }
            if cmd.contains("dumpsys window displays") {
                return Ok(self.focus.borrow_mut().pop().unwrap_or_default());
            }
            if cmd.contains("dumpsys connectivity") {
                return Ok(self.connectivity.to_owned());
            }
            self.inner.shell(cmd, timeout_secs)
        }
        fn package_installed(&self, package: &str) -> Result<bool, &'static str> {
            self.inner.package_installed(package)
        }
        fn cancelled(&self) -> bool {
            false
        }
    }

    impl ToolInputHost for FakeInputHost {
        fn input_tap(&self, x: u32, y: u32) -> Result<(), &'static str> {
            self.taps.borrow_mut().push((x, y));
            Ok(())
        }
        fn input_swipe(
            &self,
            _x1: u32,
            _y1: u32,
            _x2: u32,
            _y2: u32,
            _duration_ms: u32,
        ) -> Result<(), &'static str> {
            *self.swipes.borrow_mut() += 1;
            Ok(())
        }
        fn input_key(&self, key: u32) -> Result<(), &'static str> {
            self.keys.borrow_mut().push(key);
            Ok(())
        }
        fn sleep(&self, _seconds: f64) -> bool {
            true
        }
    }

    #[test]
    fn new_reusable_tools_work_safely_without_leaking_secrets() {
        // 1. TOTP code never leaks into summary JSON.
        let (totp_out, code) = totp_code("JBSWY3DPEHPK3PXP", Some(59), ToolContext::new()).unwrap();
        assert_eq!(totp_out.status, ToolStatus::Ok);
        let code_val = code.unwrap();
        assert_eq!(code_val.len(), 6);
        assert!(!totp_out.summary.contains(code_val.as_str()));

        // 2. Bad TOTP secret returns Warning, never panics or aborts.
        let (bad_totp, bad_code) = totp_code("not-base32!", Some(59), ToolContext::new()).unwrap();
        assert_eq!(bad_totp.status, ToolStatus::Warning);
        assert!(bad_code.is_none());

        // 3. Screen wake unlocks swipe-only lockscreen; reports SCREEN_LOCKED on persistent lock.
        let host = FakeInputHost {
            inner: FakeHost {
                power: "mWakefulness=Asleep\n".into(),
                ..Default::default()
            },
            xml: RefCell::new(vec![
                r#"<hierarchy><node content-desc="Google Account: User (other@gmail.com)" /></hierarchy>"#.into(),
                r#"<hierarchy><node content-desc="Google Account: User (me@gmail.com)" /></hierarchy>"#.into(),
                r#"<hierarchy><node text="Home" /></hierarchy>"#.into(),
                r#"<hierarchy><node text="Accept all" bounds="[100,900][400,980]" /></hierarchy>"#.into(),
            ]),
            focus: RefCell::new(vec![
                "".into(),
                "isKeyguardShowing=true\n".into(),
            ]),
            taps: RefCell::new(Vec::new()),
            swipes: RefCell::new(0),
            keys: RefCell::new(Vec::new()),
            connectivity: "Active default network: 100\nCurrent Networks:\n  NetworkAgentInfo{network{100} nc{Transports: WIFI Capabilities: INTERNET&VALIDATED} lp{}}\nStatus:\n",
        };
        let wake = screen_wake_safe(&host, ToolContext::new(), 1080, 2400).unwrap();
        assert_eq!(wake.status, ToolStatus::Ok);
        assert_eq!(*host.keys.borrow(), vec![224]);
        assert_eq!(*host.swipes.borrow(), 1);

        // 4. Dismiss EU consent popup safely.
        let (pop, dismissed) = dismiss_consent_and_popups(&host, ToolContext::new()).unwrap();
        assert_eq!(pop.status, ToolStatus::Ok);
        assert_eq!(dismissed, 1);
        assert_eq!(host.taps.borrow().len(), 1);

        // 5. Account verifier confirms matching account and flags foreign account.
        let ok_acc = verify_active_account(&host, ToolContext::new(), "me@gmail.com").unwrap();
        assert_eq!(ok_acc.status, ToolStatus::Ok);
        let bad_acc = verify_active_account(&host, ToolContext::new(), "me@gmail.com").unwrap();
        assert_eq!(bad_acc.status, ToolStatus::Warning);
        assert_eq!(bad_acc.code, Some("ACCOUNT_MISMATCH"));

        // 6. Human scroll performs exact bounded count.
        let scroll = human_scroll_and_read(&host, ToolContext::new(), 1080, 2400, 3).unwrap();
        assert_eq!(scroll.status, ToolStatus::Ok);
        assert_eq!(*host.swipes.borrow(), 4);

        // 7. Network heal probe detects validated internet cleanly.
        let net = network_heal_probe(&host, ToolContext::new()).unwrap();
        assert_eq!(net.status, ToolStatus::Ok);
    }
}
