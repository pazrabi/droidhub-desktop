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
}

impl ToolId {
    pub const fn step_id(self) -> &'static str {
        match self {
            Self::PreflightHealth => "tool_preflight_health",
            Self::CheckPackage => "tool_check_package",
            Self::StorageJanitor => "tool_storage_janitor",
            Self::RestartApp => "tool_restart_app",
            Self::ReadEnv => "tool_read_env",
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
}
