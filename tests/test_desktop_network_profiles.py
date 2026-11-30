from dataclasses import replace
import sqlite3
from threading import Event
from unittest.mock import patch

import pytest

from desktop.device_input import claim_device_input
from desktop.input_journal import InputJournalError
from desktop.network_profiles import NetworkProfiles
from desktop.usb_proxy import USBProxyError
from tests.test_desktop_usb_proxy import phone


class FakeAndroid:
    adb_path = "fake-adb"

    def __init__(self):
        self.devices = [phone(), phone("USB_B", "12")]
        self.values = {}
        self.writes = []
        self.reads = []
        self.fail_readback = False
        self.after_write = None
        self.instance = "a" * 64

    def list_devices(self):
        return self.devices

    def setting(self, _adb, transport, key, value=None):
        if value is None:
            self.reads.append((transport, key))
            if self.fail_readback and self.writes and key == "http_proxy":
                raise USBProxyError("Нет ответа")
            return self.values.get((transport, key), "null")
        self.writes.append((transport, key, value))
        self.values[transport, key] = value
        if self.after_write is not None:
            self.after_write()


@pytest.fixture(autouse=True)
def isolate_input_journal(tmp_path, monkeypatch):
    monkeypatch.setattr("desktop.device_input.get_default_storage_dir", lambda: tmp_path)


@pytest.fixture
def android(tmp_path, monkeypatch):
    adb = FakeAndroid()
    monkeypatch.setattr("desktop.network_profiles._setting", adb.setting)
    monkeypatch.setattr("desktop.usb_proxy.local_adb_server_instance", lambda: adb.instance)
    return adb, tmp_path / "network-profiles.sqlite3"


def test_restore_respects_original_per_phone_and_distinguishes_clear(android):
    adb, path = android
    adb.values["11", "http_proxy"] = "old.example:123"
    profiles = NetworkProfiles(adb, path)
    applied, = profiles.run(["USB_A"], "apply", "new.example:80")
    assert (applied.status, applied.assigned, applied.observed) == (
        "applied", "new.example:80", "new.example:80"
    )
    assert applied.checked_at is not None
    assert profiles.run(["USB_B"], "apply", "other.example:82")[0].ok
    assert profiles.run(["USB_A"], "clear")[0].status == "cleared"
    restored, = NetworkProfiles(adb, path).run(["USB_A"], "restore")
    assert restored.status == "restored"
    assert restored.assigned is None
    assert adb.values["11", "http_proxy"] == "old.example:123"
    assert adb.values["12", "http_proxy"] == "other.example:82"


def test_read_after_restart_resolves_unknown_and_restores(android):
    adb, path = android
    adb.fail_readback = True
    result, = NetworkProfiles(adb, path).run(["USB_A"], "apply", "new.example:80")
    assert result.status == "unknown" and result.observed is None
    with pytest.raises(InputJournalError):
        with claim_device_input("USB_A"):
            pytest.fail("Unknown proxy result did not block other input")
    with claim_device_input("USB_B"):
        pass
    with sqlite3.connect(path) as db:
        assert db.execute("SELECT original, requested FROM proxy_state").fetchone() == (":0", "new.example:80")
    recovered = NetworkProfiles(adb, path)
    assert recovered.run(["USB_A"], "restore")[0].status == "unknown"
    assert len(adb.writes) == 1
    disconnected = adb.devices
    adb.devices = []
    assert recovered.run(["USB_A"], "read")[0].status == "unknown"
    adb.devices = disconnected
    adb.fail_readback = False
    assert recovered.run(["USB_A"], "read")[0].status == "read"
    with claim_device_input("USB_A"):
        pass
    assert recovered.run(["USB_A"], "restore")[0].status == "restored"
    assert adb.values["11", "http_proxy"] == ":0"


@pytest.mark.parametrize("existing", [False, True])
def test_server_change_after_intent_before_command_preserves_journal(android, monkeypatch, existing):
    adb, path = android
    profiles = NetworkProfiles(adb, path)
    if existing:
        assert profiles.run(["USB_A"], "apply", "previous.example:80")[0].ok
    else:
        assert profiles.run(["USB_A"], "read")[0].ok
    adb.writes.clear()
    with sqlite3.connect(path) as db:
        previous = db.execute("SELECT * FROM proxy_state").fetchall()

    def instance_after_intent():
        with sqlite3.connect(path) as db:
            pending = db.execute("SELECT requested FROM proxy_state WHERE serial = 'USB_A'").fetchone()
        return "b" * 64 if pending and pending[0] else adb.instance

    monkeypatch.setattr("desktop.usb_proxy.local_adb_server_instance", instance_after_intent)
    result, = profiles.run(["USB_A"], "apply", "new.example:80")
    assert result.status == "failed"
    assert "Экземпляр ADB изменился" in result.message
    assert adb.writes == []
    with sqlite3.connect(path) as db:
        assert db.execute("SELECT * FROM proxy_state").fetchall() == previous


def test_server_change_after_command_keeps_intent_and_skips_readback(android):
    adb, path = android
    adb.after_write = lambda: setattr(adb, "instance", "b" * 64)
    profiles = NetworkProfiles(adb, path)

    result, = profiles.run(["USB_A"], "apply", "new.example:80")
    assert result.status == "unknown"
    assert adb.writes == [("11", "http_proxy", "new.example:80")]
    assert adb.reads.count(("11", "http_proxy")) == 1
    assert profiles.run(["USB_A"], "clear")[0].status == "unknown"
    assert len(adb.writes) == 1
    assert profiles.run(["USB_A"], "read")[0].observed == "new.example:80"


def test_group_cancellation_and_external_change_leave_other_phone_intact(android):
    adb, path = android
    stop = Event()
    adb.after_write = stop.set
    profiles = NetworkProfiles(adb, path)
    first, second = profiles.run(["USB_A", "USB_B"], "apply", "new.example:80", cancelled=stop.is_set)
    assert [first.status, second.status] == ["applied", "cancelled"]
    adb.values["11", "http_proxy"] = "external.example:80"
    restored, = profiles.run(["USB_A"], "restore")
    assert restored.status == "conflict"
    assert restored.observed == "external.example:80"
    assert adb.writes == [("11", "http_proxy", "new.example:80")]


@pytest.mark.parametrize("conflict", [False, True])
def test_transport_change_and_managed_pac_do_not_write(android, conflict):
    adb, path = android
    profiles = NetworkProfiles(adb, path)
    initial = adb.devices.copy()
    original_setting = adb.setting

    def change_transport(*args, **kwargs):
        value = original_setting(*args, **kwargs)
        if conflict:
            adb.devices[1] = replace(initial[1], transport_id=initial[0].transport_id)
        else:
            adb.devices[0] = replace(initial[0], transport_id="99")
        return value

    with patch("desktop.network_profiles._setting", side_effect=change_transport):
        assert profiles.run(["USB_A"], "apply", "new.example:80")[0].status == "failed"
    adb.devices = initial
    adb.values["12", "global_http_proxy_pac"] = "https://proxy.example/pac?secret=value"
    result, = profiles.run(["USB_B"], "apply", "new.example:80")
    assert result.status == "conflict"
    assert "secret" not in result.message
    assert adb.writes == []


def test_concurrent_write_on_same_phone_is_rejected(android):
    adb, path = android
    attempts = []
    profiles = NetworkProfiles(adb, path)
    adb.after_write = lambda: attempts.extend(
        NetworkProfiles(adb, path).run(["USB_A"], "clear")
    )
    assert profiles.run(["USB_A"], "apply", "new.example:80")[0].status == "applied"
    assert attempts[0].status == "failed"
    assert len(adb.writes) == 1


def test_named_profiles_survive_version_one_journal_and_reopen(android):
    adb, path = android
    with sqlite3.connect(path) as db:
        db.execute("""
            CREATE TABLE proxy_state (
                serial TEXT PRIMARY KEY, original TEXT, confirmed TEXT, requested TEXT,
                action TEXT, operation_id TEXT, transport_id TEXT, updated_at TEXT
            )
        """)
        db.execute("PRAGMA user_version = 1")
        db.execute("INSERT INTO proxy_state VALUES ('USB_A', ':0', ':0', NULL, 'clear', 'op', '11', 'old')")
    profiles = NetworkProfiles(adb, path)
    profiles.save_proxy_profile("Офис", "proxy.example:8080")
    assert NetworkProfiles(adb, path).saved_proxy_profiles() == {"Офис": "proxy.example:8080"}
    assert profiles.run(["USB_A"], "restore")[0].status == "restored"
    with pytest.raises(sqlite3.IntegrityError):
        profiles.save_proxy_profile("Офис", "other.example:80")
    with pytest.raises(ValueError):
        profiles.save_proxy_profile("С паролем", "secret@proxy.example:80")
