"""Сквозные проверки подключения Desktop с локальным сервером и имитатором Keychain."""

from contextlib import contextmanager
from dataclasses import dataclass, field
import gc
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Event, Thread
import time
import tkinter as tk
from types import SimpleNamespace

import pytest

from desktop.app_ui import hub as hub_ui
from desktop.ui import DesktopApp
from desktop.adb_client import DeviceInfo
from desktop.binaries import BinaryInfo
from desktop.controller import AppController
from desktop.hub_client import HubClient, HubDevice
from desktop.hub_connection_settings import (
    HubConnectionSettings,
    HubConnectionStore,
    HubSettingsCorruptError,
    HubSettingsError,
)


FIRST_TOKEN = "first-test-secret"
SECOND_TOKEN = "second-test-secret"


class FakeKeychain:
    def __init__(self):
        self.tokens = {}
        self.deny_access = False

    def _check_access(self):
        if self.deny_access:
            raise HubSettingsError("Связка ключей macOS недоступна.")

    def read(self, account):
        self._check_access()
        return self.tokens.get(account)

    def write(self, account, token):
        self._check_access()
        self.tokens[account] = token

    def delete(self, account):
        self._check_access()
        self.tokens.pop(account, None)


@dataclass
class LocalHub:
    token: str
    requests: list[str | None] = field(default_factory=list)
    status: int | None = 200
    battery: int = 30
    hold: Event | None = None


@contextmanager
def serve(hub):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_GET(self):
            assert self.path == "/api/devices"
            auth = self.headers.get("Authorization")
            hub.requests.append(auth)
            hold = hub.hold
            if hold is not None:
                hold.wait(timeout=5)
            status = hub.status
            if status is None:
                return  # Обрыв до получения HTTP-ответа
            if auth != f"Bearer {hub.token}":
                status = 401
            body = json.dumps([{"id": "hub-device", "battery": hub.battery}]).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            if status == 200:
                self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            if hub.hold is not None:
                hub.hold.set()
            server.shutdown()
            worker.join()


@pytest.fixture
def keychain():
    return FakeKeychain()


def usb_device(serial):
    return DeviceInfo(
        serial=serial, state="device", state_display="Готов", is_network=False,
        connection_type="USB", is_ready=True, model="USB Phone",
    )


@pytest.fixture
def desktop(tmp_path, monkeypatch, keychain):
    clock = SimpleNamespace(now=100.0)
    monkeypatch.setattr(hub_ui, "time", SimpleNamespace(monotonic=lambda: clock.now, time=time.time))
    monkeypatch.setattr("desktop.controller.find_adb", lambda _: BinaryInfo("adb", True, "/fake/adb"))
    monkeypatch.setattr("desktop.controller.find_scrcpy", lambda _: BinaryInfo("scrcpy", False))
    monkeypatch.setattr("desktop.device_groups.get_default_storage_dir", lambda: tmp_path)
    open_link_service = hub_ui.open_link_service
    monkeypatch.setattr(hub_ui, "open_link_service", lambda url: open_link_service(url, storage_dir=tmp_path))
    devices = [usb_device("LOCAL_USB")]
    path = tmp_path / "hub_connection.json"
    apps = []

    def launch(*, inventory=None):
        try:
            root = tk.Tk()
        except tk.TclError:
            pytest.skip("Графический дисплей недоступен")
        root.withdraw()
        controller = AppController()
        controller.adb_client.list_devices = lambda: devices[:]
        app = DesktopApp(
            root, controller, hub_settings=HubConnectionStore(path, keychain),
            hub_inventory=inventory,
        )
        apps.append(app)
        return app

    yield SimpleNamespace(launch=launch, clock=clock, path=path, devices=devices)
    for app in reversed(apps):
        if not app._is_closing:
            app.on_close()
    apps.clear()
    gc.collect()


def until(app, condition, timeout=4):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        # Опрос в главном потоке Tk без обработки нативных событий скрытых окон.
        app.root.after_cancel(app._hub_poll_timer)
        app.root.after_cancel(app._device_poll_timer)
        app._poll_hub_queue()
        app._poll_device_queue()
        if condition():
            return
        time.sleep(0.01)
    pytest.fail(f"Ожидание истекло. Статус Hub: {app.hub_status_msg_label.cget('text')}")


def pump(app, seconds=0.25):
    deadline = time.monotonic() + seconds
    until(app, lambda: time.monotonic() >= deadline)


def enter_connection(app, url, token):
    app._hub_url_var.set(url)
    app._hub_token_var.set(token)
    app.btn_hub_connect.invoke()


def status(app):
    return app.hub_status_msg_label.cget("text")


def test_default_hub_uses_existing_keychain_token_without_settings(desktop, keychain, monkeypatch):
    hub = LocalHub(FIRST_TOKEN)
    with serve(hub) as url:
        monkeypatch.setattr(hub_ui, "DEFAULT_HUB_URL", url)
        keychain.tokens[HubClient.server_key_for(url)] = FIRST_TOKEN
        assert not desktop.path.exists()
        app = desktop.launch()
        until(app, lambda: status(app) == "Данные обновлены")
        assert app.notebook.select() == str(app.park_view)
        assert "hub:hub-device" in app.park_view._cards
        assert hub.requests == [f"Bearer {FIRST_TOKEN}"]


def test_bundled_hub_reader_connects_and_refreshes_without_desktop_keychain(desktop, keychain):
    keychain.deny_access = True
    calls = []

    def inventory():
        calls.append(True)
        return [HubDevice.from_dict({"id": "helper-device", "name": "Helper phone"})]

    app = desktop.launch(inventory=inventory)
    until(app, lambda: "hub:helper-device" in app.park_view._cards)
    assert app.notebook.select() == str(app.park_view)
    assert calls == [True]
    assert not desktop.path.exists()
    desktop.clock.now += hub_ui.HUB_REFRESH_INTERVAL
    until(app, lambda: len(calls) == 2)


def test_remember_restart_and_opt_out(desktop, keychain, caplog):
    hub = LocalHub(FIRST_TOKEN)
    with serve(hub) as url:
        app = desktop.launch()
        assert app.hub_startup_var.get() is True
        enter_connection(app, url, FIRST_TOKEN)
        until(app, lambda: not app._hub_settings_writes and desktop.path.exists())
        assert status(app) == "Данные обновлены"
        assert json.loads(desktop.path.read_text()) == {"url": url, "connect_on_startup": True}
        assert keychain.tokens == {HubClient.server_key_for(url): FIRST_TOKEN}
        app.on_close()

        app = desktop.launch()
        until(app, lambda: status(app) == "Данные обновлены")
        assert app.hub_url_entry.get() == url
        assert app.hub_token_entry.get() == ""
        assert app._bridge_thread is None
        assert hub.requests == [f"Bearer {FIRST_TOKEN}"] * 2

        app.hub_startup_check.invoke()
        until(app, lambda: not app._hub_settings_writes and status(app) == "Данные обновлены")
        assert keychain.tokens == {}
        assert json.loads(desktop.path.read_text()) == {"url": url, "connect_on_startup": False}
        assert len(hub.requests) == 2
        app.on_close()

        app = desktop.launch()
        pump(app)
        assert app.hub_startup_var.get() is False
        assert app.hub_url_entry.get() == url
        assert len(hub.requests) == 2
        assert FIRST_TOKEN not in caplog.text


def test_corrupt_settings_recover_after_manual_connection(desktop, keychain):
    corrupt = '{"url":'
    desktop.path.write_text(corrupt, encoding="utf-8")
    hub = LocalHub(FIRST_TOKEN)
    with serve(hub) as url:
        app = desktop.launch()
        warning = app.hub_settings_msg_label
        assert app.notebook.select() == str(app.park_view)
        assert "проверьте настройки" in app.hub_indicator.cget("text")
        assert warning.winfo_manager() == "pack"
        assert "повреждён" in warning.cget("text")
        assert "вручную" in warning.cget("text")
        assert app.hub_startup_var.get() is True
        assert app._hub_startup_token is None
        assert not hub.requests
        assert desktop.path.read_text(encoding="utf-8") == corrupt

        enter_connection(app, url, FIRST_TOKEN)
        until(app, lambda: status(app) == "Данные обновлены" and not app._hub_settings_writes)
        assert not warning.winfo_manager()
        assert json.loads(desktop.path.read_text(encoding="utf-8")) == {
            "url": url, "connect_on_startup": True,
        }
        assert keychain.tokens == {HubClient.server_key_for(url): FIRST_TOKEN}
        app.on_close()

        app = desktop.launch()
        until(app, lambda: status(app) == "Данные обновлены")
        assert app.hub_url_entry.get() == url
        assert app.hub_token_entry.get() == ""
        assert hub.requests == [f"Bearer {FIRST_TOKEN}"] * 2


def test_network_loss_backoff_periodic_refresh_and_independent_usb(desktop):
    hub = LocalHub(FIRST_TOKEN)
    with serve(hub) as url:
        app = desktop.launch()
        enter_connection(app, url, FIRST_TOKEN)
        until(app, lambda: status(app) == "Данные обновлены")
        assert app.controller.hub_devices[0].battery == 30

        hub.status = None
        desktop.clock.now += hub_ui.HUB_REFRESH_INTERVAL
        until(app, lambda: "Повтор через 2 с" in status(app))
        assert "Связь потеряна" in status(app)
        assert "Данные устарели" in app.hub_summary_label.cget("text")
        row, = app.hub_tree.get_children()
        assert "stale" in app.hub_tree.item(row, "tags")

        new_device = usb_device("NEW_LOCAL_USB")
        desktop.devices.append(new_device)
        pump(app)  # Даём завершиться начальному ADB-обновлению.
        app.trigger_refresh()
        until(app, lambda: any(
            app.tree.item(row, "values")[0] == new_device.serial for row in app.tree.get_children()
        ))
        assert app.controller.get_device(new_device.serial) == new_device
        assert len(hub.requests) == 2

        hub.status = 503
        for delay, next_delay in zip((2, 4, 8, 16, 32, 60), (4, 8, 16, 32, 60, 60)):
            previous_requests = len(hub.requests)
            desktop.clock.now += delay
            until(app, lambda: (
                len(hub.requests) == previous_requests + 1
                and app._hub_due_at == desktop.clock.now + next_delay
            ))
            assert "HTTP 503" in status(app)

        hub.status = 200
        hub.battery = 71
        desktop.clock.now += 60
        until(app, lambda: status(app) == "Данные обновлены")
        row, = app.hub_tree.get_children()
        assert "stale" not in app.hub_tree.item(row, "tags")
        assert app.controller.hub_devices[0].battery == 71
        assert app.controller.get_device(new_device.serial) == new_device

        hub.battery = 88
        desktop.clock.now += hub_ui.HUB_REFRESH_INTERVAL
        until(app, lambda: app.controller.hub_devices[0].battery == 88)


@pytest.mark.parametrize("code", [401, 403])
def test_invalid_token_waits_for_manual_action(desktop, keychain, code):
    hub = LocalHub(FIRST_TOKEN, status=code)
    with serve(hub) as url:
        app = desktop.launch()
        token = SECOND_TOKEN if code == 401 else FIRST_TOKEN
        enter_connection(app, url, token)
        until(app, lambda: f"HTTP {code}" in status(app))
        assert "ручное подключение" in status(app)
        desktop.clock.now += 1000
        pump(app)
        assert hub.requests == [f"Bearer {token}"]
        assert not desktop.path.exists()
        assert not keychain.tokens

        hub.status = 200
        app._hub_token_var.set(FIRST_TOKEN)
        app.btn_hub_connect.invoke()
        until(app, lambda: status(app) == "Данные обновлены")


def test_url_change_drops_inflight_response_and_scopes_token(desktop, keychain):
    old_hub = LocalHub(FIRST_TOKEN, hold=Event())
    new_hub = LocalHub(SECOND_TOKEN, battery=99, hold=Event())
    with serve(old_hub) as old_url, serve(new_hub) as new_url:
        app = desktop.launch()
        enter_connection(app, old_url, FIRST_TOKEN)
        until(app, lambda: bool(old_hub.requests))
        app._hub_url_var.set(new_url)
        assert app.hub_token_entry.get() == ""
        app.btn_hub_connect.invoke()
        assert "Укажите токен" in status(app)
        pump(app)
        assert not new_hub.requests

        app._hub_token_var.set(SECOND_TOKEN)
        app.btn_hub_connect.invoke()
        pump(app)
        assert not new_hub.requests  # Старый запрос всё ещё занимает слот.
        old_hub.hold.set()
        until(app, lambda: bool(new_hub.requests))
        assert new_hub.requests == [f"Bearer {SECOND_TOKEN}"]
        assert not app.hub_tree.get_children()
        assert not desktop.path.exists()
        assert keychain.tokens == {}
        assert app.controller.hub_devices == []

        new_hub.hold.set()
        until(app, lambda: status(app) == "Данные обновлены" and not app._hub_settings_writes)
        assert app.controller.hub_devices[0].battery == 99
        assert keychain.tokens == {HubClient.server_key_for(new_url): SECOND_TOKEN}


def test_keychain_denial_keeps_manual_connection_usable(desktop, keychain):
    hub = LocalHub(FIRST_TOKEN)
    with serve(hub) as url:
        HubConnectionStore(desktop.path, keychain).save_verified(url, FIRST_TOKEN, True)
        keychain.deny_access = True
        app = desktop.launch()
        until(app, lambda: "подключитесь вручную" in status(app))
        assert "Связка ключей" in app.hub_settings_msg_label.cget("text")
        assert not hub.requests

        app._hub_token_var.set(FIRST_TOKEN)
        app.btn_hub_connect.invoke()
        until(app, lambda: status(app) == "Данные обновлены" and not app._hub_settings_writes)
        assert "Можно подключаться вручную" in app.hub_settings_msg_label.cget("text")
        assert hub.requests == [f"Bearer {FIRST_TOKEN}"]


def test_close_discards_inflight_success(desktop, keychain):
    hub = LocalHub(FIRST_TOKEN, hold=Event())
    with serve(hub) as url:
        app = desktop.launch()
        enter_connection(app, url, FIRST_TOKEN)
        until(app, lambda: bool(hub.requests))
        app.on_close()
        hub.hold.set()

        deadline = time.monotonic() + 4
        while app.controller._is_hub_refreshing and time.monotonic() < deadline:
            time.sleep(0.01)
        assert not app.controller._is_hub_refreshing
        assert not app.controller.hub_devices
        assert app._hub_queue.empty()
        assert not desktop.path.exists()
        assert not keychain.tokens


def test_settings_use_normalized_api_url_and_remove_previous_secret(tmp_path, keychain):
    store = HubConnectionStore(tmp_path / "hub_connection.json", keychain)
    assert store.load() == HubConnectionSettings()
    store.save_verified("https://HUB.EXAMPLE.test/site/api/", FIRST_TOKEN, True)
    assert store.read_token("https://hub.example.test:443/site/api/devices") == FIRST_TOKEN
    with pytest.raises(HubSettingsError, match="нет токена"):
        store.read_token("https://hub.example.test:443/other/api/devices")
    store.save_verified("https://other.example.test", SECOND_TOKEN, True)
    assert keychain.tokens == {"https://other.example.test:443/api/devices": SECOND_TOKEN}
    store.disable_startup()
    assert keychain.tokens == {}
    assert store.load() == HubConnectionSettings("https://other.example.test", False)


def test_settings_read_error_does_not_trigger_repair(tmp_path, keychain, monkeypatch):
    path = tmp_path / "hub_connection.json"
    store = HubConnectionStore(path, keychain)
    url = "https://hub.example.test"
    store.save_verified(url, FIRST_TOKEN, True)
    original = path.read_bytes()

    def deny_read(self):
        raise PermissionError

    with monkeypatch.context() as patch:
        patch.setattr(type(path), "read_bytes", deny_read)
        with pytest.raises(HubSettingsError, match="Не удалось прочитать файл") as error:
            store.save_verified(url, SECOND_TOKEN, True)
        assert not isinstance(error.value, HubSettingsCorruptError)

    assert path.read_bytes() == original
    assert keychain.tokens == {HubClient.server_key_for(url): FIRST_TOKEN}


def test_failed_keychain_deletion_durably_disables_autostart(tmp_path, keychain):
    store = HubConnectionStore(tmp_path / "hub_connection.json", keychain)
    url = "https://hub.example.test"
    store.save_verified(url, FIRST_TOKEN, True)
    keychain.deny_access = True
    with pytest.raises(HubSettingsError, match="Не удалось удалить"):
        store.disable_startup()
    assert store.load() == HubConnectionSettings(url, False)
    keychain.deny_access = False
    store.disable_startup()
    assert keychain.tokens == {}
