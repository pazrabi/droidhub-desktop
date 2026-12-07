"""Вспомогательные модули для прогрева: 2FA TOTP, Telegram-уведомления и проверка аккаунтов."""

from __future__ import annotations

import base64
from dataclasses import dataclass
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import struct
import time
import urllib.error
import urllib.parse
import urllib.request

from desktop.link_storage import get_default_storage_dir

_TOTP_CANDIDATE_RE = re.compile(r"(?:^|[^A-Za-z0-9])([A-Za-z2-7][A-Za-z2-7\s\-]{14,79}[A-Za-z2-7])(?:$|[^A-Za-z0-9])")
_GOOGLE_ACCOUNT_RE = re.compile(r"Account\s*\{\s*name=([^,\s\}]+)\s*,\s*type=com\.google\s*\}")
_EMAIL_RE = re.compile(r"\b([A-Za-z0-9._%+-]+@(?:gmail|googlemail)\.com)\b", re.IGNORECASE)


def extract_totp_secret(text: str) -> str | None:
    """Извлекает 16–64 символьный Base32 2FA-ключ из заметок или текста."""
    if not isinstance(text, str) or not text.strip():
        return None
    for line in text.splitlines():
        cleaned_line = line.strip()
        if not cleaned_line:
            continue
        # Убираем возможный префикс вроде '2fa:' или 'totp:'
        if ":" in cleaned_line:
            head, tail = cleaned_line.split(":", 1)
            if head.strip().lower() in {"2fa", "totp", "secret", "key", "otp", "ключ"}:
                cleaned_line = tail.strip()
        compact = re.sub(r"[\s\-]+", "", cleaned_line).upper()
        if 16 <= len(compact) <= 64 and re.fullmatch(r"[A-Z2-7]+", compact):
            return compact
        for match in _TOTP_CANDIDATE_RE.finditer(cleaned_line):
            candidate = re.sub(r"[\s\-]+", "", match.group(1)).upper()
            if 16 <= len(candidate) <= 64 and re.fullmatch(r"[A-Z2-7]+", candidate):
                return candidate
    return None


def generate_totp_code(secret: str, *, for_time: float | None = None, step_seconds: int = 30) -> str:
    """Вычисляет 6-значный TOTP-код (RFC 6238, совместимый с 2fa.live и Google Authenticator)."""
    compact = re.sub(r"[\s\-=]+", "", secret).upper()
    if not compact or not re.fullmatch(r"[A-Z2-7]+", compact):
        raise ValueError("Некорректный Base32 ключ 2FA.")
    padding = "=" * ((8 - len(compact) % 8) % 8)
    key = base64.b32decode(compact + padding, casefold=True)
    now = time.time() if for_time is None else float(for_time)
    counter = int(now // step_seconds)
    msg = struct.pack(">Q", counter)
    digest = hmac.new(key, msg, hashlib.sha1).digest()
    offset = digest[-1] & 0x0F
    code_int = struct.unpack(">I", digest[offset : offset + 4])[0] & 0x7FFFFFFF
    return f"{code_int % 1_000_000:06d}"


def parse_google_accounts(dumpsys_output: str) -> list[str]:
    """Извлекает список Google-аккаунтов из вывода `dumpsys account`."""
    if not isinstance(dumpsys_output, str) or not dumpsys_output:
        return []
    seen: list[str] = []
    for match in _GOOGLE_ACCOUNT_RE.finditer(dumpsys_output):
        email = match.group(1).strip()
        if email and email.lower() not in {item.lower() for item in seen}:
            seen.append(email)
    return seen


def detect_other_google_emails(xml_text: str, target_email: str) -> list[str]:
    """Находит в UI-дампе видимые Gmail-адреса, отличающиеся от целевого."""
    if not isinstance(xml_text, str) or not xml_text:
        return []
    target_norm = target_email.strip().lower()
    others: list[str] = []
    for match in _EMAIL_RE.finditer(xml_text):
        found = match.group(1).strip()
        if found.lower() != target_norm and found.lower() not in {o.lower() for o in others}:
            others.append(found)
    return others


@dataclass(frozen=True)
class TelegramNotifyConfig:
    bot_token: str = ""
    chat_id: str = ""

    @property
    def configured(self) -> bool:
        return bool(self.bot_token.strip() and self.chat_id.strip())


def telegram_config_path(path: str | Path | None = None) -> Path:
    return (
        Path(path).expanduser()
        if path is not None
        else get_default_storage_dir() / "telegram_notify.json"
    )


def load_telegram_config(path: str | Path | None = None) -> TelegramNotifyConfig:
    """Загружает настройки Telegram из переменных окружения или локального конфига."""
    env_token = os.environ.get("DROIDHUB_TG_BOT_TOKEN", "").strip()
    env_chat = os.environ.get("DROIDHUB_TG_CHAT_ID", "").strip()
    if env_token and env_chat:
        return TelegramNotifyConfig(bot_token=env_token, chat_id=env_chat)

    cfg_path = telegram_config_path(path)
    if cfg_path.is_file():
        try:
            data = json.loads(cfg_path.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                token = str(data.get("bot_token") or env_token).strip()
                chat = str(data.get("chat_id") or env_chat).strip()
                return TelegramNotifyConfig(bot_token=token, chat_id=chat)
        except (OSError, json.JSONDecodeError):
            pass
    return TelegramNotifyConfig(bot_token=env_token, chat_id=env_chat)


def save_telegram_config(bot_token: str, chat_id: str, path: str | Path | None = None) -> Path:
    """Сохраняет настройки Telegram-бота локально с ограниченными правами."""
    cfg_path = telegram_config_path(path)
    cfg_path.parent.mkdir(parents=True, exist_ok=True)
    tmp = cfg_path.with_suffix(".tmp")
    payload = {"bot_token": bot_token.strip(), "chat_id": chat_id.strip()}
    tmp.write_text(json.dumps(payload, indent=2, ensure_ascii=False), encoding="utf-8")
    try:
        os.chmod(tmp, 0o600)
    except OSError:
        pass
    tmp.replace(cfg_path)
    return cfg_path


class TelegramNotifier:
    """Отправляет уведомления о ходе и сбоях прогрева в Telegram."""

    def __init__(self, config: TelegramNotifyConfig | None = None, *, enabled: bool = True) -> None:
        self._config = config if config is not None else load_telegram_config()
        self._enabled = enabled

    @property
    def enabled(self) -> bool:
        return self._enabled and self._config.configured

    def send(self, message: str, *, timeout: float = 5.0) -> bool:
        if not self.enabled or not message.strip():
            return False
        url = f"https://api.telegram.org/bot{self._config.bot_token}/sendMessage"
        data = urllib.parse.urlencode({
            "chat_id": self._config.chat_id,
            "text": message[:3900],
            "disable_web_page_preview": "true",
        }).encode("utf-8")
        req = urllib.request.Request(url, data=data, method="POST")
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return 200 <= getattr(resp, "status", 200) < 300
        except (urllib.error.URLError, OSError, ValueError):
            return False
