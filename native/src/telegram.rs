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

struct Destination {
    token: Secret,
    chat: Secret,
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
fn response(status: u16, bytes: &[u8]) -> Result<Value> {
    if status != 200 || bytes.len() > 65536 {
        return Err(FAILED);
    }
    let mut payload: Value = serde_json::from_slice(bytes).map_err(|_| FAILED)?;
    if payload["ok"] != true || !payload["result"].is_object() {
        return Err(FAILED);
    }
    Ok(payload["result"].take())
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
    fn call(&self, method: &str, fields: &[(&str, &str)]) -> Result<Value> {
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
pub(crate) fn send(message: &str) -> bool {
    let Ok(d) = crate::hub_client::background_read(Destination::load) else {
        return false;
    };
    let text = format!("[DroidHub Desktop] {message}");
    d.call("sendMessage", &[("chat_id", &d.chat), ("text", &text)])
        .is_ok()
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
            .map_err(|_| "Не удалось сохранить подключение Telegram.")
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
}
