"""Telegram delivery shared by Desktop notification producers."""

from dataclasses import dataclass, field
import json
import os
import re
import sys
from urllib.parse import urlencode
from urllib.request import HTTPRedirectHandler, Request, build_opener

from desktop.hub_connection_settings import HubSettingsError, MacOSKeychain


class TelegramError(RuntimeError):
    """Safe error without credentials or Telegram response contents."""


class _TelegramKeychain(MacOSKeychain):
    SERVICE = 'site.molokohub.droidhub.desktop.telegram'


_ACCOUNT = 'notification-destination'


class _NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


@dataclass(frozen=True)
class TelegramDestination:
    token: str = field(repr=False)
    chat_id: str = field(repr=False)

    def __post_init__(self):
        if (not isinstance(self.token, str) or not re.fullmatch(r'[0-9]{1,24}:[A-Za-z0-9_-]{1,128}', self.token)
                or not isinstance(self.chat_id, str) or not re.fullmatch(r'-?[0-9]{1,20}', self.chat_id)):
            raise TelegramError('Проверьте токен бота и числовой ID чата.')

    @classmethod
    def from_json(cls, data):
        try:
            fields = json.loads(data)
            return cls(fields['token'], fields['chat_id'])
        except (ValueError, KeyError, TypeError, RecursionError):
            raise TelegramError('Неверный формат настройки Telegram.') from None

    def _call(self, method: str, **fields) -> dict:
        request = Request(f'https://api.telegram.org/bot{self.token}/{method}', data=urlencode(fields).encode())
        try:
            with build_opener(_NoRedirect()).open(request, timeout=8) as response:
                payload = json.loads(response.read(65536))
            if payload['ok'] is True and isinstance(payload['result'], dict):
                return payload['result']
        except (OSError, ValueError, KeyError, TypeError, RecursionError):
            pass
        raise TelegramError(f'Ответ Telegram для {method} не подтверждён.')

    def verify(self) -> str:
        bot = self._call('getMe')
        chat = self._call('getChat', chat_id=self.chat_id)
        username = bot.get('username')
        if (bot.get('is_bot') is not True or not isinstance(username, str)
                or not re.fullmatch(r'[A-Za-z0-9_]{1,64}', username)
                or str(chat.get('id')) != self.chat_id):
            raise TelegramError('Telegram не подтвердил бота или выбранный чат.')
        return username

    def send(self, message: str) -> None:
        self._call('sendMessage', chat_id=self.chat_id, text=f'[DroidHub Desktop] {message}')


def load_destination(*, allow_prompt: bool = False) -> TelegramDestination:
    token = os.environ.get('DROIDHUB_TELEGRAM_BOT_TOKEN', '')
    chat = os.environ.get('DROIDHUB_TELEGRAM_CHAT_ID', '')
    if token or chat:
        return TelegramDestination(token, chat)
    if sys.platform == 'darwin':
        try:
            record = _TelegramKeychain(allow_prompt=allow_prompt).read(_ACCOUNT)
        except HubSettingsError as exc:
            raise TelegramError(f'Не удалось прочитать подключение Telegram из Связки ключей: {exc}') from None
        if record:
            return TelegramDestination.from_json(record)
    raise TelegramError('Подключение Telegram не настроено.')


def connection_command(*, provision: bool) -> int:
    try:
        if provision:
            if sys.platform != 'darwin':
                raise TelegramError('Для этой ОС используйте переменные окружения фонового процесса.')
            data = sys.stdin.buffer.read(4097)
            if not data or len(data) > 4096:
                raise TelegramError('Ожидается настройка Telegram через stdin.')
            destination = TelegramDestination.from_json(data)
            username = destination.verify()
            payload = json.dumps({'token': destination.token, 'chat_id': destination.chat_id})
            _TelegramKeychain(allow_prompt=True).write(_ACCOUNT, payload)
        else:
            username = load_destination().verify()
    except TelegramError as exc:
        print(exc, file=sys.stderr)
        return 1
    except (HubSettingsError, OSError):
        print('Не удалось сохранить подключение Telegram в Связке ключей.', file=sys.stderr)
        return 1
    print(f'Telegram @{username}: бот и чат подтверждены.')
    return 0
