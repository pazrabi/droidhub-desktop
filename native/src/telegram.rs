//! Optional delivery for the scheduler. No destination is read during preview.
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use std::io::Read;
use zeroize::Zeroizing;

type Secret = Zeroizing<String>;
type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "Проверьте токен Telegram и числовой ID чата.";
const FAILED: &str = "Telegram не подтвердил запрос.";
const MISSING: &str = "Подключение Telegram не настроено.";

#[derive(Clone)]
struct Destination {
    token: Secret,
    chat: Secret,
}

static DEST_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<Destination>>> =
    std::sync::OnceLock::new();
static LAST_TG_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn dest_cache() -> &'static std::sync::Mutex<Option<Destination>> {
    DEST_CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

fn load_cached_background() -> Result<Destination> {
    if let Ok(guard) = dest_cache().lock() {
        if let Some(d) = guard.as_ref() {
            return Ok(d.clone());
        }
    }
    let d = crate::hub_client::background_read(Destination::load)?;
    if let Ok(mut guard) = dest_cache().lock() {
        *guard = Some(d.clone());
    }
    Ok(d)
}

fn clear_dest_cache() {
    if let Ok(mut guard) = dest_cache().lock() {
        *guard = None;
    }
}

fn log_tg_error(context: &str, err: &str) {
    if !LAST_TG_FAILED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        eprintln!("[telegram] {context}: {err}");
    }
}

fn log_tg_ok() {
    if LAST_TG_FAILED.swap(false, std::sync::atomic::Ordering::AcqRel) {
        eprintln!("[telegram] подключение восстановлено");
    }
}

fn digits(s: &str, limit: usize) -> bool {
    (1..=limit).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}
fn valid_name(s: &str, limit: usize, dash: bool) -> bool {
    (1..=limit).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || (dash && b == b'-'))
}
#[cfg(any(windows, target_os = "macos"))]
fn key() -> Result<keyring::Entry> {
    keyring::Entry::new(
        "site.molokohub.droidhub.desktop.telegram",
        "notification-destination",
    )
    .map_err(|_| MISSING)
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotCommand {
    Status,
    Pause(Option<String>),
    Resume(Option<String>),
    Cancel(Option<String>),
    CheckRegion(Option<String>),
    Help,
}

fn response_value(status: u16, bytes: &[u8]) -> Result<Value> {
    if status != 200 || bytes.len() > 65536 {
        return Err(FAILED);
    }
    let mut payload: Value = serde_json::from_slice(bytes).map_err(|_| FAILED)?;
    if payload["ok"] != true {
        return Err(FAILED);
    }
    Ok(payload["result"].take())
}

fn response(status: u16, bytes: &[u8]) -> Result<Value> {
    let val = response_value(status, bytes)?;
    if !val.is_object() {
        return Err(FAILED);
    }
    Ok(val)
}

pub fn parse_command(text: &str) -> Option<BotCommand> {
    let trimmed = text.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let raw_cmd = parts.next()?;
    let cmd = raw_cmd
        .split('@')
        .next()
        .unwrap_or(raw_cmd)
        .to_ascii_lowercase();
    let arg = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    match cmd.as_str() {
        "/status" | "/stat" | "/s" => Some(BotCommand::Status),
        "/pause" | "/hold" => Some(BotCommand::Pause(arg)),
        "/resume" | "/continue" | "/go" => Some(BotCommand::Resume(arg)),
        "/stop" | "/cancel" | "/end" => Some(BotCommand::Cancel(arg)),
        "/region" | "/geo" => Some(BotCommand::CheckRegion(arg)),
        "/help" | "/start" => Some(BotCommand::Help),
        _ => None,
    }
}

fn parse_updates(
    expected_chat_id: &str,
    bytes: &[u8],
    status: u16,
) -> Result<(i64, Vec<BotCommand>)> {
    let result = response_value(status, bytes)?;
    let Some(items) = result.as_array() else {
        return Err(FAILED);
    };
    let mut next_offset = 0i64;
    let mut commands = Vec::new();
    for update in items {
        if let Some(uid) = update["update_id"].as_i64() {
            next_offset = next_offset.max(uid.saturating_add(1));
        }
        let msg = &update["message"];
        if !msg.is_object() {
            continue;
        }
        let chat_ok = msg["chat"]["id"]
            .as_i64()
            .is_some_and(|id| id.to_string() == expected_chat_id);
        // Never allow foreign Telegram chats to control devices or plans.
        if !chat_ok {
            continue;
        }
        if let Some(text) = msg["text"].as_str() {
            if let Some(cmd) = parse_command(text) {
                commands.push(cmd);
            }
        }
    }
    Ok((next_offset, commands))
}
impl Destination {
    fn new(token: Secret, chat: Secret) -> Result<Self> {
        let (id, secret) = token.split_once(':').ok_or(INVALID)?;
        if !digits(id, 24)
            || !valid_name(secret, 128, true)
            || !digits(chat.strip_prefix('-').unwrap_or(&chat), 20)
        {
            return Err(INVALID);
        }
        Ok(Self { token, chat })
    }
    fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > 4096 {
            return Err(INVALID);
        }
        let mut v: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        let mut take = |key: &str| match v.get_mut(key).map(Value::take) {
            Some(Value::String(s)) => Ok(Zeroizing::new(s)),
            _ => Err(INVALID),
        };
        Self::new(take("token")?, take("chat_id")?)
    }
    fn load() -> Result<Self> {
        let get = |key| match std::env::var(key) {
            Ok(s) => Ok(Zeroizing::new(s)),
            Err(std::env::VarError::NotPresent) => Ok(Secret::default()),
            Err(_) => Err(INVALID),
        };
        let token = get("DROIDHUB_TELEGRAM_BOT_TOKEN")?;
        let chat = get("DROIDHUB_TELEGRAM_CHAT_ID")?;
        if !token.is_empty() || !chat.is_empty() {
            return Self::new(token, chat);
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            let data = Zeroizing::new(key()?.get_password().map_err(|_| MISSING)?);
            Self::parse(data.as_bytes())
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        Err(MISSING)
    }
    fn call_raw(&self, method: &str, fields: &[(&str, &str)]) -> Result<(u16, Vec<u8>)> {
        let url = Zeroizing::new(format!(
            "https://api.telegram.org/bot{}/{method}",
            self.token.as_str()
        ));
        let mut res = crate::hub_client::agent()
            .post(url.as_str())
            .send_form(fields.iter().copied())
            .map_err(|_| FAILED)?;
        let status = res.status().as_u16();
        let bytes = res
            .body_mut()
            .with_config()
            .limit(65536)
            .read_to_vec()
            .map_err(|_| FAILED)?;
        Ok((status, bytes))
    }
    fn call(&self, method: &str, fields: &[(&str, &str)]) -> Result<Value> {
        let (status, bytes) = self.call_raw(method, fields)?;
        response(status, &bytes)
    }
    fn verify(&self) -> Result<()> {
        let bot = self.call("getMe", &[])?;
        if bot["is_bot"] != true
            || !bot["username"]
                .as_str()
                .is_some_and(|s| valid_name(s, 64, false))
        {
            return Err(FAILED);
        }
        let chat = self.call("getChat", &[("chat_id", &self.chat)])?;
        if chat["id"]
            .as_i64()
            .is_none_or(|id| id.to_string() != self.chat.as_str())
        {
            return Err(FAILED);
        }
        Ok(())
    }
}
/// Sends a native macOS desktop notification banner (safe argv passing, no shell).
pub fn notify_desktop(message: &str) {
    #[cfg(target_os = "macos")]
    {
        let trimmed: String = message.trim().chars().take(220).collect();
        if trimmed.is_empty() {
            return;
        }
        let _ = std::process::Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "display notification (item 1 of argv) with title \"DroidHub Desktop\" sound name \"default\"",
                "-e",
                "end run",
                "--",
                &trimmed,
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = message;
    }
}

/// Sends an alert to macOS desktop notifications and (when enabled) Telegram.
pub fn notify_all(message: &str, send_tg: bool) {
    notify_desktop(message);
    if send_tg {
        let _ = send(message);
    }
}

pub fn send(message: &str) -> bool {
    let d = match load_cached_background() {
        Ok(d) => d,
        Err(err) => {
            log_tg_error("не удалось прочитать настройки бота", err);
            return false;
        }
    };
    let text = format!("[DroidHub Desktop] {message}");
    match d.call("sendMessage", &[("chat_id", &d.chat), ("text", &text)]) {
        Ok(_) => {
            log_tg_ok();
            true
        }
        Err(err) => {
            log_tg_error("не удалось отправить сообщение", err);
            false
        }
    }
}
pub fn poll_commands(offset: i64) -> Result<(i64, Vec<BotCommand>)> {
    let d = match load_cached_background() {
        Ok(d) => d,
        Err(err) => {
            log_tg_error("не удалось прочитать настройки бота", err);
            return Err(err);
        }
    };
    let offset_str = offset.max(0).to_string();
    let (status, bytes) = d
        .call_raw(
            "getUpdates",
            &[
                ("offset", &offset_str),
                ("timeout", "0"),
                ("allowed_updates", r#"["message"]"#),
            ],
        )
        .map_err(|err| {
            log_tg_error("не удалось получить команды", err);
            err
        })?;
    let (next, cmds) = parse_updates(d.chat.as_str(), &bytes, status)?;
    log_tg_ok();
    Ok((offset.max(next), cmds))
}
pub fn check() -> Result<()> {
    Destination::load()?.verify()
}
pub fn provision(input: impl Read) -> Result<()> {
    let mut raw = Zeroizing::new(Vec::new());
    input
        .take(4097)
        .read_to_end(&mut raw)
        .map_err(|_| INVALID)?;
    let d = Destination::parse(&raw)?;
    #[cfg(any(windows, target_os = "macos"))]
    {
        d.verify()?;
        let data = Zeroizing::new(format!(
            r#"{{"token":"{}","chat_id":"{}"}}"#,
            d.token.as_str(),
            d.chat.as_str()
        ));
        key()?
            .set_password(&data)
            .map_err(|_| "Не удалось сохранить подключение Telegram.")?;
        clear_dest_cache();
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        drop(d);
        Err("Используйте переменные окружения Telegram.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn destination_validation() {
        for (token, chat) in [("1:x_Y-z", "-123"), ("123:a", "0")] {
            assert!(Destination::parse(
                json!({"token":token,"chat_id":chat}).to_string().as_bytes()
            )
            .is_ok())
        }
        for (token, chat) in [
            ("1:a/b", "1"),
            ("1:a?", "1"),
            ("1:a", "--2"),
            ("1:a", "@chat"),
            ("x:y", "2"),
            ("1:", "1"),
            ("1:x", "-"),
            ("1:x", "123456789012345678901"),
        ] {
            assert!(Destination::parse(
                json!({"token":token,"chat_id":chat}).to_string().as_bytes()
            )
            .is_err())
        }
        assert!(Destination::parse(&[0; 4097]).is_err());
        assert!(Destination::parse(b"null").is_err());
    }
    #[test]
    fn only_confirmed_object() {
        let ok = br#"{"ok":true,"result":{}}"#;
        assert_eq!(response(200, ok), Ok(json!({})));
        for status in [301, 302, 307, 401, 500] {
            assert_eq!(response(status, ok), Err(FAILED))
        }
        for data in [
            r#"{"ok":false,"result":{}}"#,
            r#"{"ok":true,"result":true}"#,
            "private",
        ] {
            assert_eq!(response(200, data.as_bytes()), Err(FAILED))
        }
    }
    #[test]
    fn parses_commands_and_rejects_foreign_chats() {
        assert_eq!(parse_command("/status"), Some(BotCommand::Status));
        assert_eq!(
            parse_command("/STATUS@DroidHubBot"),
            Some(BotCommand::Status)
        );
        assert_eq!(
            parse_command("/pause DE"),
            Some(BotCommand::Pause(Some("DE".into())))
        );
        assert_eq!(parse_command("/resume"), Some(BotCommand::Resume(None)));
        assert_eq!(
            parse_command("/stop 3113"),
            Some(BotCommand::Cancel(Some("3113".into())))
        );
        assert_eq!(
            parse_command("/region GB"),
            Some(BotCommand::CheckRegion(Some("GB".into())))
        );
        assert_eq!(parse_command("/help"), Some(BotCommand::Help));
        assert_eq!(parse_command("hello"), None);
        assert_eq!(parse_command("/unknown"), None);

        let payload = json!({
            "ok": true,
            "result": [
                {"update_id": 10, "message": {"chat": {"id": 999}, "text": "/stop"}},
                {"update_id": 11, "message": {"chat": {"id": -123}, "text": "/pause DE"}},
                {"update_id": 12, "message": {"chat": {"id": -123}, "text": "/status@bot"}}
            ]
        })
        .to_string();
        let (next, cmds) = parse_updates("-123", payload.as_bytes(), 200).unwrap();
        assert_eq!(next, 13);
        assert_eq!(
            cmds,
            vec![BotCommand::Pause(Some("DE".into())), BotCommand::Status]
        );
    }
}
