import json
from unittest.mock import Mock

import pytest

from desktop.telegram_notifications import TelegramDestination, TelegramError


def test_verification_reads_existing_bot_and_chat_without_sending(monkeypatch):
    call = Mock(side_effect=[{'username': 'fixture_bot', 'is_bot': True}, {'id': -42}])
    monkeypatch.setattr(TelegramDestination, '_call', call)
    target = TelegramDestination.from_json(json.dumps({'token': '123:secret', 'chat_id': '-42'}))
    assert target.verify() == 'fixture_bot'
    assert [entry.args[0] for entry in call.call_args_list] == ['getMe', 'getChat']
    assert 'secret' not in repr(target)


def test_mismatched_chat_is_rejected(monkeypatch):
    call = Mock(side_effect=[{'username': 'fixture_bot', 'is_bot': True}, {'id': 42}])
    monkeypatch.setattr(TelegramDestination, '_call', call)
    with pytest.raises(TelegramError):
        TelegramDestination('123:secret', '-42').verify()
