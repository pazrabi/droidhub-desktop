"""Обновление таблицы хаба после смены статуса USB-моста."""

import queue
from threading import Event
from unittest.mock import Mock, call

import pytest

from desktop.hub_client import HubDevice
from desktop.app_ui.hub import _HubSession
from desktop.ui import DesktopApp


@pytest.fixture
def app():
    desktop = DesktopApp.__new__(DesktopApp)
    desktop._is_closing = False
    desktop._bridge_thread = Mock()
    desktop._bridge_thread.is_alive.return_value = True
    desktop._bridge_stop = Event()
    desktop._bridge_messages = queue.SimpleQueue()
    desktop._bridge_refresh_url = None
    desktop._hub_queue = queue.Queue()
    desktop._current_hub_request_id = 1
    desktop._hub_due_at = None
    desktop._hub_session = _HubSession("https://hub.example.test", "test-token")
    desktop.btn_hub_connect = Mock()
    desktop.bridge_button = Mock()
    desktop.bridge_status = Mock()
    desktop.hub_url_entry = Mock(**{"get.return_value": "https://hub.example.test"})
    desktop.root = Mock(**{"winfo_exists.return_value": False})
    desktop._poll_preview = Mock()
    desktop._poll_hub_settings = Mock()
    desktop._update_device_names = Mock()
    events = Mock()
    desktop._render_hub_devices = events.render
    desktop._accept_link_server = events.apply_links
    desktop.controller = Mock()
    desktop.controller.fetch_hub_devices_async = events.refresh
    return desktop, events


def test_bridge_messages_wait_for_inflight_result_and_coalesce(app):
    desktop, events = app
    desktop._bridge_messages.put("Нет связи с сервером")
    desktop._bridge_messages.put("USB-устройств передано: 2")

    desktop._poll_hub_queue()

    assert desktop.bridge_status.config.call_args == call(text="USB-устройств передано: 2")
    assert desktop._bridge_messages.empty()
    events.refresh.assert_not_called()

    devices = [HubDevice(id="phone", online=True)]
    desktop._hub_queue.put((1, devices, None))
    desktop._poll_hub_queue()
    desktop._poll_hub_queue()

    assert events.mock_calls == [
        call.apply_links(devices), call.render(devices),
        call.refresh(
            base_url="https://hub.example.test", token="test-token",
            result_queue=desktop._hub_queue, request_id=2,
        ),
    ]


def test_stopping_bridge_does_not_refresh_edited_url(app):
    desktop, events = app
    desktop._bridge_stop.set()
    desktop._bridge_thread.is_alive.return_value = False
    desktop._poll_hub_queue()
    assert desktop._bridge_thread is None
    assert desktop.bridge_status.config.call_args == call(text="USB-мост остановлен")

    desktop.hub_url_entry.get.return_value = "https://unsent.example.test"
    desktop._hub_session = None  # Редактирование URL сбрасывает сеанс.
    desktop._poll_hub_queue()
    events.refresh.assert_not_called()

    desktop.hub_url_entry.get.return_value = "https://hub.example.test"
    desktop._poll_hub_queue()
    events.refresh.assert_not_called()
