//! Сценарий `account_warmup` v1.2.0 («Прогрев аккаунтов»).
//!
//! Порт `desktop/account_warmup.py` (`run_vault_account_warmup` / `run_account_warmup`):
//! выполняет пошаговый прогрев выбранной площадки (`browser`, `youtube`, `telegram`, `vk`,
//! `tiktok`, `instagram`) для одного USB-устройства с аккаунтом из Хранилища,
//! проверкой страны выходного IP, двухэтапной авторизацией и поведенческими циклами.

use crate::google_warmup::{AccountCredentials, WarmupDevice, WarmupEnv};
use crate::warmup_helpers::{
    extract_content_edit_texts, find_action_button, parse_screen_dimensions, url_encode_query,
};
use serde_json::{json, Value};

pub const SCENARIO_VERSION: &str = "1.2.0";

pub const STEP_TRANSPORT: &str = "transport";
pub const STEP_NETWORK_PREFLIGHT: &str = "network_preflight";
pub const STEP_ACCOUNT_LOOKUP: &str = "account_lookup";
pub const STEP_APP_LAUNCH: &str = "app_launch";
pub const STEP_AUTH: &str = "auth";
pub const STEP_WARMUP: &str = "warmup";

pub const ACCOUNT_NOT_ASSIGNED: &str = "ACCOUNT_NOT_ASSIGNED";
pub const APP_NOT_FOUND: &str = "APP_NOT_FOUND";
pub const NETWORK_COUNTRY_MISMATCH: &str = "NETWORK_COUNTRY_MISMATCH";
pub const USB_SESSION_CHANGED: &str = "USB_SESSION_CHANGED";
pub const INPUT_OUTCOME_UNKNOWN: &str = "INPUT_OUTCOME_UNKNOWN";
pub const INPUT_BUSY_OR_PENDING: &str = "INPUT_BUSY_OR_PENDING";
pub const INPUT_JOURNAL_FAILED: &str = "INPUT_JOURNAL_FAILED";

pub const PLATFORMS: &[&str] = &[
    "browser",
    "youtube",
    "telegram",
    "vk",
    "tiktok",
    "instagram",
];

pub const REQUIRED_COUNTRIES: &[&str] = &[
    "",
    "ANY_FOREIGN",
    "US",
    "BG",
    "DE",
    "NL",
    "GB",
    "FR",
    "IT",
    "ES",
    "PL",
    "TR",
    "KZ",
    "FI",
    "SE",
    "CA",
    "JP",
    "SG",
    "AU",
];

const SEARCH_TOPICS: &[&str] = &[
    "новости технологий",
    "погода на неделю",
    "интересные рецепты",
    "новинки кино 2026",
    "путешествия по миру",
    "спорт и тренировки",
    "музыкальные новинки",
];

const LOGIN_NEXT_BUTTONS: &[&str] = &["Далее", "Next", "Продолжить", "Continue", "Вход", "Войти"];

const PASSWORD_NEXT_BUTTONS: &[&str] =
    &["Далее", "Next", "Войти", "Sign in", "Log in", "Продолжить"];

pub fn platform_package(platform: &str) -> &str {
    match platform {
        "browser" => "com.android.chrome",
        "youtube" => "com.google.android.youtube",
        "telegram" => "org.telegram.messenger",
        "vk" => "com.vkontakte.android",
        "tiktok" => "com.zhiliaoapp.musically",
        "instagram" => "com.instagram.android",
        other => other,
    }
}

pub fn platform_auth_url(platform: &str) -> &'static str {
    match platform {
        "youtube" => "https://m.youtube.com/signin",
        "telegram" => "https://web.telegram.org",
        "vk" => "https://m.vk.com/login",
        "tiktok" => "https://www.tiktok.com/login",
        "instagram" => "https://www.instagram.com/accounts/login/",
        _ => "https://accounts.google.com/AddSession",
    }
}

pub fn platform_feed_url(platform: &str) -> &'static str {
    match platform {
        "youtube" => "https://www.youtube.com",
        "telegram" => "https://web.telegram.org",
        "vk" => "https://m.vk.com/feed",
        "tiktok" => "https://www.tiktok.com",
        "instagram" => "https://www.instagram.com/",
        _ => "https://www.google.com",
    }
}

pub fn valid_platform(platform: &str) -> bool {
    PLATFORMS.contains(&platform)
}

pub fn valid_required_country(country: &str) -> bool {
    if country.is_empty() || country == "ANY_FOREIGN" {
        return true;
    }
    country.len() == 2 && country.bytes().all(|b| b.is_ascii_uppercase())
}

#[derive(Debug, Clone)]
pub struct AccountWarmupOptions {
    pub account_entry_id: String,
    pub platform: String,
    pub duration_cycles: u32,
    pub required_country: String,
}

impl Default for AccountWarmupOptions {
    fn default() -> Self {
        Self {
            account_entry_id: String::new(),
            platform: "browser".to_owned(),
            duration_cycles: 5,
            required_country: String::new(),
        }
    }
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 32) as u32
    }

    fn f64(&mut self) -> f64 {
        (self.next_u32() as f64) / (u32::MAX as f64 + 1.0)
    }

    fn range_u32(&mut self, low: u32, high: u32) -> u32 {
        if high <= low {
            return low;
        }
        let span = high - low + 1;
        low + (self.next_u32() % span)
    }

    fn range_i32(&mut self, low: i32, high: i32) -> i32 {
        if high <= low {
            return low;
        }
        let span = (high - low) as u32 + 1;
        low + (self.next_u32() % span) as i32
    }

    fn range_f64(&mut self, low: f64, high: f64) -> f64 {
        low + self.f64() * (high - low).max(0.0)
    }
}

fn is_unsafe_retry_code(code: &str) -> bool {
    matches!(
        code,
        USB_SESSION_CHANGED | INPUT_OUTCOME_UNKNOWN | INPUT_BUSY_OR_PENDING | INPUT_JOURNAL_FAILED
    )
}

fn dump_ui_xml(dev: &dyn WarmupDevice) -> String {
    let _ = dev.shell("uiautomator dump /data/local/tmp/window_dump.xml", 6);
    dev.shell("cat /data/local/tmp/window_dump.xml", 4)
        .unwrap_or_default()
}

fn screen_dims(dev: &dyn WarmupDevice) -> (u32, u32) {
    dev.shell("wm size", 4)
        .ok()
        .map(|raw| parse_screen_dimensions(&raw))
        .unwrap_or((720, 1600))
}

fn perform_auth(
    dev: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    account: &AccountCredentials,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool, &'static str> {
    if account.login.is_empty() {
        return Ok(true);
    }

    let (screen_w, screen_h) = screen_dims(dev);
    let xml_text = dump_ui_xml(dev);

    if xml_text.contains("myaccount.google.com") || xml_text.contains("Вы вошли") {
        return Ok(true);
    }

    let content_fields = extract_content_edit_texts(&xml_text, screen_h);
    let is_google_flow = xml_text.contains("com.google.android.gms")
        || xml_text.contains("accounts.google.com")
        || xml_text.contains("android.webkit.WebView");

    // Stage 1: login
    if let Some(&(lx, ly)) = content_fields.first() {
        dev.input_tap(lx, ly)?;
    } else if is_google_flow {
        dev.input_tap(screen_w / 2, ((screen_h as f64) * 0.32) as u32)?;
    } else {
        dev.input_key(61)?;
    }

    if !env.sleep(0.5, cancelled) {
        return Ok(false);
    }
    dev.input_text(&account.login)?;
    if !env.sleep(0.5, cancelled) {
        return Ok(false);
    }

    if let Some((bx, by)) = find_action_button(&xml_text, LOGIN_NEXT_BUTTONS) {
        dev.input_tap(bx, by)?;
    } else if is_google_flow {
        dev.input_tap(
            ((screen_w as f64) * 0.82) as u32,
            ((screen_h as f64) * 0.98) as u32,
        )?;
    } else {
        dev.input_key(66)?;
    }

    if account.password.is_empty() {
        return Ok(true);
    }

    if !env.sleep(3.0, cancelled) {
        return Ok(false);
    }

    // Stage 2: password
    let xml_pass = dump_ui_xml(dev);
    let pass_fields = extract_content_edit_texts(&xml_pass, screen_h);
    if let Some(&(px, py)) = pass_fields.first() {
        dev.input_tap(px, py)?;
    } else if is_google_flow || xml_pass.contains("com.google.android.gms") {
        dev.input_tap(screen_w / 2, ((screen_h as f64) * 0.35) as u32)?;
    } else {
        dev.input_key(61)?;
    }

    if !env.sleep(0.5, cancelled) {
        return Ok(false);
    }
    dev.input_text(&account.password)?;
    if !env.sleep(0.5, cancelled) {
        return Ok(false);
    }

    if let Some((bx, by)) = find_action_button(&xml_pass, PASSWORD_NEXT_BUTTONS) {
        dev.input_tap(bx, by)?;
    } else if is_google_flow || xml_pass.contains("com.google.android.gms") {
        dev.input_tap(
            ((screen_w as f64) * 0.82) as u32,
            ((screen_h as f64) * 0.98) as u32,
        )?;
    } else {
        dev.input_key(66)?;
    }

    if !env.sleep(3.5, cancelled) {
        return Ok(false);
    }
    Ok(true)
}

pub fn run(
    device_id: &str,
    options: &AccountWarmupOptions,
    dev: &dyn WarmupDevice,
    env: &dyn WarmupEnv,
    cancelled: &dyn Fn() -> bool,
    on_step: &mut dyn FnMut(&Value),
) -> Value {
    let mut steps: Vec<Value> = Vec::new();
    let mut last_ok_step: Option<&'static str> = None;

    let build = |status: &str,
                 step: Option<&'static str>,
                 code: Option<&'static str>,
                 safe_retry: bool,
                 steps: &[Value],
                 last_ok: Option<&'static str>|
     -> Value {
        let mut out = json!({
            "device_id": device_id,
            "route": "usb",
            "status": status,
            "safe_retry": safe_retry,
            "steps": steps,
        });
        if let Some(s) = step {
            out["step"] = json!(s);
        }
        if let Some(c) = code {
            out["code"] = json!(c);
        }
        if let Some(ok) = last_ok {
            out["last_ok_step"] = json!(ok);
        }
        out
    };

    if cancelled() {
        return build("cancelled", None, None, true, &steps, last_ok_step);
    }

    let mut record =
        |step_id: &'static str, outcome: Result<bool, &'static str>| -> Result<(), Value> {
            if cancelled() {
                return Err(build(
                    "cancelled",
                    Some(step_id),
                    None,
                    true,
                    &steps,
                    last_ok_step,
                ));
            }
            match outcome {
                Ok(true) => {
                    let entry = json!({"id": step_id, "status": "succeeded"});
                    on_step(&entry);
                    steps.push(entry);
                    last_ok_step = Some(step_id);
                    Ok(())
                }
                Ok(false) => {
                    if cancelled() {
                        return Err(build(
                            "cancelled",
                            Some(step_id),
                            None,
                            true,
                            &steps,
                            last_ok_step,
                        ));
                    }
                    let entry = json!({"id": step_id, "status": "failed"});
                    on_step(&entry);
                    steps.push(entry);
                    Err(build(
                        "failed",
                        Some(step_id),
                        None,
                        true,
                        &steps,
                        last_ok_step,
                    ))
                }
                Err(code) => {
                    let safe_retry = !is_unsafe_retry_code(code);
                    let entry = json!({"id": step_id, "status": "failed", "code": code});
                    on_step(&entry);
                    steps.push(entry);
                    Err(build(
                        "failed",
                        Some(step_id),
                        Some(code),
                        safe_retry,
                        &steps,
                        last_ok_step,
                    ))
                }
            }
        };

    // 1. Transport check
    if let Err(res) = record(STEP_TRANSPORT, dev.check_transport().map(|()| true)) {
        return res;
    }

    // 1.5. Network country preflight (optional)
    let required_country = options.required_country.trim();
    if !required_country.is_empty() {
        let net_res = dev
            .check_network(required_country, 300)
            .map(|()| true)
            .map_err(|code| {
                if is_unsafe_retry_code(code) {
                    code
                } else {
                    NETWORK_COUNTRY_MISMATCH
                }
            });
        if let Err(res) = record(STEP_NETWORK_PREFLIGHT, net_res) {
            return res;
        }
    }

    if cancelled() {
        return build(
            "cancelled",
            Some(STEP_ACCOUNT_LOOKUP),
            None,
            true,
            &steps,
            last_ok_step,
        );
    }

    // 2. Account lookup from Vault
    let account = if options.account_entry_id.trim().is_empty() {
        Err(ACCOUNT_NOT_ASSIGNED)
    } else {
        env.load_account(options.account_entry_id.trim())
    };
    let account = match account {
        Ok(acc) if !acc.login.is_empty() => {
            if let Err(res) = record(STEP_ACCOUNT_LOOKUP, Ok(true)) {
                return res;
            }
            acc
        }
        Ok(_) => {
            return record(STEP_ACCOUNT_LOOKUP, Err(ACCOUNT_NOT_ASSIGNED)).unwrap_err();
        }
        Err(code) => {
            return record(STEP_ACCOUNT_LOOKUP, Err(code)).unwrap_err();
        }
    };

    if cancelled() {
        return build(
            "cancelled",
            Some(STEP_APP_LAUNCH),
            None,
            true,
            &steps,
            last_ok_step,
        );
    }

    // 3. Launch app or browser auth page
    let platform = {
        let p = options.platform.trim().to_ascii_lowercase();
        if p.is_empty() {
            "browser".to_owned()
        } else {
            p
        }
    };
    let pkg_name = platform_package(&platform).to_owned();
    let mut browser_pkg: Option<&'static str> = None;

    let launch_outcome = if platform == "browser" {
        let auth_url = platform_auth_url(&platform);
        match dev.package_installed("com.android.chrome") {
            Ok(has_chrome) => {
                browser_pkg = has_chrome.then_some("com.android.chrome");
                dev.open_url(auth_url, browser_pkg).map(|()| true)
            }
            Err(code) => Err(code),
        }
    } else {
        match dev.package_installed(&pkg_name) {
            Ok(false) => Err(APP_NOT_FOUND),
            Ok(true) => dev.launch_app(&pkg_name).map(|()| true),
            Err(code) => Err(code),
        }
    };
    if let Err(res) = record(STEP_APP_LAUNCH, launch_outcome) {
        return res;
    }

    if cancelled() || !env.sleep(3.0, cancelled) {
        return build(
            "cancelled",
            Some(STEP_AUTH),
            None,
            true,
            &steps,
            last_ok_step,
        );
    }

    // 4. Authentication
    let auth_outcome = perform_auth(dev, env, &account, cancelled);
    drop(account);
    if let Err(res) = record(STEP_AUTH, auth_outcome) {
        return res;
    }

    if cancelled() {
        return build(
            "cancelled",
            Some(STEP_WARMUP),
            None,
            true,
            &steps,
            last_ok_step,
        );
    }

    // 5. Behavioral warmup cycles
    let cycles = options.duration_cycles.clamp(1, 100);
    let seed = device_id.bytes().fold(env.now_secs().to_bits(), |acc, b| {
        acc.wrapping_mul(31).wrapping_add(b as u64)
    });
    let mut rng = Rng::new(seed);

    let warmup_outcome = (|| -> Result<bool, &'static str> {
        if platform == "browser" {
            let feed_url = platform_feed_url(&platform);
            dev.open_url(feed_url, browser_pkg)?;
            if !env.sleep(2.5, cancelled) {
                return Ok(false);
            }
        }

        let (screen_w, screen_h) = screen_dims(dev);
        for i in 1..=cycles {
            if cancelled() {
                return Ok(false);
            }

            let scroll_down = rng.f64() < 0.8;
            let start_x = rng.range_u32(
                ((screen_w as f64) * 0.4) as u32,
                ((screen_w as f64) * 0.65) as u32,
            );
            let end_x = (start_x as i32 + rng.range_i32(-40, 40))
                .clamp(1, screen_w.saturating_sub(1) as i32) as u32;
            let (start_y, end_y) = if scroll_down {
                (
                    rng.range_u32(
                        ((screen_h as f64) * 0.75) as u32,
                        ((screen_h as f64) * 0.88) as u32,
                    ),
                    rng.range_u32(
                        ((screen_h as f64) * 0.25) as u32,
                        ((screen_h as f64) * 0.38) as u32,
                    ),
                )
            } else {
                (
                    rng.range_u32(
                        ((screen_h as f64) * 0.28) as u32,
                        ((screen_h as f64) * 0.42) as u32,
                    ),
                    rng.range_u32(
                        ((screen_h as f64) * 0.75) as u32,
                        ((screen_h as f64) * 0.88) as u32,
                    ),
                )
            };
            let duration = rng.range_u32(250, 500);
            dev.input_swipe(start_x, start_y, end_x, end_y, duration)?;

            let pause = rng.range_f64(2.0, 4.5);
            if !env.sleep(pause, cancelled) {
                return Ok(false);
            }

            if i % 3 == 0 {
                let tap_x = rng.range_u32(
                    ((screen_w as f64) * 0.3) as u32,
                    ((screen_w as f64) * 0.7) as u32,
                );
                let tap_y = rng.range_u32(
                    ((screen_h as f64) * 0.4) as u32,
                    ((screen_h as f64) * 0.65) as u32,
                );
                dev.input_tap(tap_x, tap_y)?;
                if !env.sleep(rng.range_f64(3.0, 6.0), cancelled) {
                    return Ok(false);
                }
                dev.input_key(4)?;
                if !env.sleep(1.0, cancelled) {
                    return Ok(false);
                }
            }

            if platform == "browser" && i % 4 == 0 {
                let idx = (rng.next_u32() as usize) % SEARCH_TOPICS.len();
                let encoded = url_encode_query(SEARCH_TOPICS[idx]);
                let search_url = format!("https://www.google.com/search?q={encoded}");
                dev.open_url(&search_url, browser_pkg)?;
                if !env.sleep(rng.range_f64(2.5, 5.0), cancelled) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    })();

    if let Err(res) = record(STEP_WARMUP, warmup_outcome) {
        return res;
    }

    build(
        "succeeded",
        Some(STEP_WARMUP),
        None,
        true,
        &steps,
        last_ok_step,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use zeroize::Zeroizing;

    #[derive(Default)]
    struct MockDevice {
        transport_err: Option<&'static str>,
        network_err: Option<&'static str>,
        installed: bool,
        xml: RefCell<Vec<String>>,
        actions: RefCell<Vec<String>>,
        swipe_err_on: Option<usize>,
        swipes: Cell<usize>,
    }

    impl WarmupDevice for MockDevice {
        fn check_transport(&self) -> Result<(), &'static str> {
            self.actions.borrow_mut().push("transport".into());
            self.transport_err.map_or(Ok(()), Err)
        }
        fn shell(&self, cmd: &str, _timeout_secs: u64) -> Result<String, &'static str> {
            if cmd == "wm size" {
                return Ok("Physical size: 1080x2400".into());
            }
            if cmd.starts_with("cat ") {
                let mut q = self.xml.borrow_mut();
                return Ok(if q.is_empty() {
                    String::new()
                } else {
                    q.remove(0)
                });
            }
            Ok(String::new())
        }
        fn write_env(&self, _cmd: &str, _action: &str) -> Result<(), &'static str> {
            Ok(())
        }
        fn input_tap(&self, x: u32, y: u32) -> Result<(), &'static str> {
            self.actions.borrow_mut().push(format!("tap:{x},{y}"));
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
            let n = self.swipes.get() + 1;
            self.swipes.set(n);
            self.actions.borrow_mut().push(format!("swipe:{n}"));
            if self.swipe_err_on == Some(n) {
                return Err(USB_SESSION_CHANGED);
            }
            Ok(())
        }
        fn input_key(&self, key: u32) -> Result<(), &'static str> {
            self.actions.borrow_mut().push(format!("key:{key}"));
            Ok(())
        }
        fn input_text(&self, text: &str) -> Result<(), &'static str> {
            self.actions.borrow_mut().push(format!("text:{text}"));
            Ok(())
        }
        fn launch_app(&self, package: &str) -> Result<(), &'static str> {
            self.actions.borrow_mut().push(format!("launch:{package}"));
            Ok(())
        }
        fn open_url(&self, url: &str, package: Option<&str>) -> Result<(), &'static str> {
            self.actions
                .borrow_mut()
                .push(format!("url:{url}:{}", package.unwrap_or("default")));
            Ok(())
        }
        fn package_installed(&self, package: &str) -> Result<bool, &'static str> {
            self.actions
                .borrow_mut()
                .push(format!("installed:{package}"));
            Ok(self.installed)
        }
        fn check_network(&self, region: &str, _max_age_secs: i64) -> Result<(), &'static str> {
            self.actions.borrow_mut().push(format!("network:{region}"));
            self.network_err.map_or(Ok(()), Err)
        }
    }

    struct MockEnv {
        account: Result<(String, String), &'static str>,
        cancel_after_sleeps: Option<usize>,
        sleeps: Cell<usize>,
    }

    impl Default for MockEnv {
        fn default() -> Self {
            Self {
                account: Ok(("user@example.com".into(), "secret123".into())),
                cancel_after_sleeps: None,
                sleeps: Cell::new(0),
            }
        }
    }

    impl WarmupEnv for MockEnv {
        fn load_account(&self, _entry_id: &str) -> Result<AccountCredentials, &'static str> {
            match &self.account {
                Ok((login, password)) => Ok(AccountCredentials {
                    login: Zeroizing::new(login.clone()),
                    password: Zeroizing::new(password.clone()),
                    totp_secret: None,
                }),
                Err(code) => Err(*code),
            }
        }
        fn notify(&self, _message: &str) {}
        fn sleep(&self, _seconds: f64, cancelled: &dyn Fn() -> bool) -> bool {
            let n = self.sleeps.get() + 1;
            self.sleeps.set(n);
            if self.cancel_after_sleeps.is_some_and(|limit| n >= limit) {
                return false;
            }
            !cancelled()
        }
        fn now_secs(&self) -> f64 {
            1_700_000_000.0
        }
    }

    #[test]
    fn browser_warmup_runs_all_steps_and_strips_sensitive_fields() {
        let login_xml = r#"<hierarchy><node class="android.widget.EditText" bounds="[100,400][900,500]" enabled="true"/><node text="Next" bounds="[700,800][950,900]" enabled="true"/></hierarchy>"#;
        let pass_xml = r#"<hierarchy><node class="android.widget.EditText" bounds="[100,420][900,520]" enabled="true"/><node text="Sign in" bounds="[700,800][950,900]" enabled="true"/></hierarchy>"#;
        let dev = MockDevice {
            installed: true,
            xml: RefCell::new(vec![login_xml.into(), pass_xml.into()]),
            ..Default::default()
        };
        let env = MockEnv::default();
        let opts = AccountWarmupOptions {
            account_entry_id: "0123456789abcdef0123456789abcdef".into(),
            platform: "browser".into(),
            duration_cycles: 4,
            required_country: "ANY_FOREIGN".into(),
        };
        let mut seen = Vec::new();
        let result = run("USB1", &opts, &dev, &env, &|| false, &mut |s| {
            seen.push(s["id"].as_str().unwrap().to_owned())
        });
        assert_eq!(result["status"], "succeeded");
        assert_eq!(result["safe_retry"], true);
        assert!(result.get("account").is_none());
        assert!(result.get("network").is_none());
        assert_eq!(
            seen,
            vec![
                "transport",
                "network_preflight",
                "account_lookup",
                "app_launch",
                "auth",
                "warmup"
            ]
        );
        let actions = dev.actions.borrow();
        assert!(actions.iter().any(|a| a == "network:ANY_FOREIGN"));
        assert!(actions.iter().any(|a| a == "text:user@example.com"));
        assert!(actions.iter().any(|a| a == "text:secret123"));
        assert!(actions
            .iter()
            .any(|a| a.starts_with("url:https://www.google.com/search?q=")));
        assert_eq!(dev.swipes.get(), 4);
    }

    #[test]
    fn missing_app_and_network_mismatch_fail_cleanly() {
        let dev = MockDevice {
            installed: false,
            ..Default::default()
        };
        let env = MockEnv::default();
        let opts = AccountWarmupOptions {
            account_entry_id: "0123456789abcdef0123456789abcdef".into(),
            platform: "youtube".into(),
            duration_cycles: 2,
            required_country: String::new(),
        };
        let result = run("USB1", &opts, &dev, &env, &|| false, &mut |_| {});
        assert_eq!(result["status"], "failed");
        assert_eq!(result["step"], "app_launch");
        assert_eq!(result["code"], APP_NOT_FOUND);
        assert_eq!(result["safe_retry"], true);

        let dev_net = MockDevice {
            network_err: Some("NETWORK_UNVERIFIED"),
            installed: true,
            ..Default::default()
        };
        let opts_net = AccountWarmupOptions {
            required_country: "DE".into(),
            ..opts
        };
        let res_net = run("USB1", &opts_net, &dev_net, &env, &|| false, &mut |_| {});
        assert_eq!(res_net["status"], "failed");
        assert_eq!(res_net["step"], "network_preflight");
        assert_eq!(res_net["code"], NETWORK_COUNTRY_MISMATCH);
    }

    #[test]
    fn usb_session_change_marks_unsafe_retry() {
        let dev = MockDevice {
            installed: true,
            xml: RefCell::new(vec!["myaccount.google.com".into()]),
            swipe_err_on: Some(2),
            ..Default::default()
        };
        let env = MockEnv::default();
        let opts = AccountWarmupOptions {
            account_entry_id: "0123456789abcdef0123456789abcdef".into(),
            platform: "youtube".into(),
            duration_cycles: 5,
            required_country: String::new(),
        };
        let result = run("USB1", &opts, &dev, &env, &|| false, &mut |_| {});
        assert_eq!(result["status"], "failed");
        assert_eq!(result["step"], "warmup");
        assert_eq!(result["code"], USB_SESSION_CHANGED);
        assert_eq!(result["safe_retry"], false);
    }

    #[test]
    fn missing_account_returns_account_not_assigned() {
        let dev = MockDevice {
            installed: true,
            ..Default::default()
        };
        let env = MockEnv {
            account: Err(ACCOUNT_NOT_ASSIGNED),
            ..Default::default()
        };
        let opts = AccountWarmupOptions {
            account_entry_id: "0123456789abcdef0123456789abcdef".into(),
            ..Default::default()
        };
        let result = run("USB1", &opts, &dev, &env, &|| false, &mut |_| {});
        assert_eq!(result["status"], "failed");
        assert_eq!(result["step"], "account_lookup");
        assert_eq!(result["code"], ACCOUNT_NOT_ASSIGNED);
        assert_eq!(result["safe_retry"], true);
    }
}
