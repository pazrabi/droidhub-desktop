"""Вспомогательные модули для прогрева: 2FA TOTP, проверка аккаунтов и штатные Telegram-уведомления."""

from __future__ import annotations

import base64
import hashlib
import hmac
import logging
import re
import struct
import time

from desktop.telegram_notifications import TelegramDestination, TelegramError, load_destination

_LOG = logging.getLogger(__name__)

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


class TelegramNotifier:
    """Отправляет уведомления прогрева через штатный модуль `desktop.telegram_notifications`."""

    def __init__(self, destination: TelegramDestination | None = None, *, enabled: bool = True) -> None:
        self._enabled = enabled
        self._destination = destination
        self.last_error: str | None = None
        if enabled and self._destination is None:
            try:
                self._destination = load_destination(allow_prompt=False)
            except TelegramError as exc:
                self._destination = None
                self.last_error = str(exc)
                _LOG.warning("Telegram-уведомления отключены: %s", exc)

    @property
    def enabled(self) -> bool:
        return self._enabled and self._destination is not None

    def send(self, message: str) -> bool:
        if not self.enabled or self._destination is None or not message.strip():
            return False
        try:
            self._destination.send(message[:3900])
            return True
        except TelegramError as exc:
            self.last_error = str(exc)
            _LOG.warning("Не удалось отправить сообщение в Telegram: %s", exc)
            return False
