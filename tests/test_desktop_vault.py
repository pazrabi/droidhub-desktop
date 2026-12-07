import gc
import sys
import tkinter as tk
from unittest.mock import Mock, patch

import pytest

from desktop.network_view import _BindingDialog
from desktop.proxy_dialog import USBProxyDialog
from desktop.vault_store import PROXY, VaultEntry, VaultError, VaultStore, _MacProtector
from desktop.vault_view import VaultView, _EntryDialog, choose_account, choose_http_proxy, choose_vless_proxy


@pytest.fixture
def store(tmp_path, monkeypatch):
    path = tmp_path / "vault.dhv"
    if sys.platform == "win32":
        return VaultStore(path)
    pytest.importorskip("cryptography")
    secrets = {}

    class Keychain:
        def read(self, account):
            return secrets.get(account)

        def write(self, account, token):
            secrets[account] = token

    protector = _MacProtector(allow_prompt=False)
    monkeypatch.setattr(protector, "_keychain", Keychain())
    return VaultStore(path, protector=protector)


def test_vault_keeps_records_encrypted_and_separates_folders(store):
    account = store.save("youtube", title="Example channel", login="owner@example.test", password="sample-pass",
                         recovery_email="recovery@example.test", profile_url="https://example.test/channel",
                         notes="Private note\nSecond line")
    proxy = store.save(PROXY, title="Example proxy", proxy_url="http://user:token@proxy.example.test:8080")
    reopened = VaultStore(store.path, protector=store._protector)
    assert reopened.get(account.id) == account
    assert reopened.list_entries("youtube") == [account]
    assert reopened.list_entries("google") == []
    assert reopened.list_entries(PROXY) == [proxy]
    encrypted = store.path.read_bytes()
    for secret in (account.title, account.login, account.password, account.notes, proxy.proxy_url):
        assert secret.encode() not in encrypted
        assert secret not in repr(account) + repr(proxy)
    if sys.platform == "darwin":
        assert store.path.stat().st_mode & 0o777 == 0o600


def test_vault_refuses_to_overwrite_a_concurrently_changed_record(store):
    original = store.save("google", title="First", login="example@example.test", password="initial")
    changed = store.save("google", previous=original, title="Updated")
    assert changed.id == original.id and changed.password == original.password
    with pytest.raises(VaultError, match="Запись изменилась"):
        store.save("google", previous=original, title="Other window")
    with pytest.raises(VaultError, match="Запись изменилась"):
        store.delete(original)
    store.delete(changed)
    assert store.list_entries("google") == []


def test_corrupt_vault_is_never_replaced_on_save(store):
    record = store.save(PROXY, title="Proxy", proxy_url="proxy.example.test:3128")
    encrypted = store.path.read_bytes()
    corrupt = encrypted[:8]
    store.path.write_bytes(corrupt)
    with pytest.raises(VaultError):
        store.save(PROXY, title="Another", proxy_url="proxy.example.test:8080")
    assert store.path.read_bytes() == corrupt
    store.path.write_bytes(encrypted)
    assert store.get(record.id) == record


@pytest.mark.parametrize(("link", "expected"), [
    ("proxy.example.test:3128", "proxy.example.test:3128"),
    ("http://proxy.example.test:3128/", "proxy.example.test:3128"),
    ("http://user:secret@proxy.example.test:3128", None),
    ("http://proxy.example.test:3128?token=secret", None),
    ("http://proxy.example.test:3128#key", None),
    ("https://proxy.example.test:3128", None),
    ("socks5://proxy.example.test:3128", None),
    ("vless://random-value@proxy.example.test:443", None),
])
def test_android_proxy_exposes_only_compatible_addresses(link, expected):
    record = VaultEntry("0" * 32, 1, PROXY, "Saved", proxy_url=link)
    assert record.http_endpoint() == expected


@pytest.fixture
def tk_root():
    try:
        root = tk.Tk()
    except tk.TclError as exc:
        pytest.skip(str(exc))
    root.withdraw()
    try:
        yield root
    finally:
        root.destroy()
        gc.collect()


def test_vault_shows_secrets_by_default_and_passes_compatible_proxies(store, tk_root):
    root = tk_root
    record = store.save(PROXY, title="HTTP test", proxy_url="http://proxy.example.test:3128")
    store.save(PROXY, title="Authenticated", proxy_url="http://user:secret@proxy.example.test:3128")
    vless = store.save(PROXY, title="VLESS", proxy_url="vless://test-token@proxy.example.test:443")
    view = VaultView(root, store=store)
    view.activate()
    assert tuple(view.folders.get_children()) == ("proxy", "accounts")
    assert tuple(view.folders.get_children("accounts")) == ("youtube", "tiktok", "instagram", "google")
    view.refresh(record.id)
    assert record.proxy_url in view.details.get("1.0", "end")
    assert view.reveal_button.cget("text") == "Скрыть"
    view.reveal_button.invoke()
    view.refresh(vless.id)
    assert vless.proxy_url not in view.details.get("1.0", "end")
    view.reveal_button.invoke()
    assert vless.proxy_url in view.details.get("1.0", "end")
    view.deactivate()
    assert vless.proxy_url not in view.details.get("1.0", "end")

    with patch("desktop.vault_view._VaultPicker") as picker:
        picker.return_value.result = record.id
        picked = choose_http_proxy(root, store)
        assert picker.call_args.args[1] == [record]
    saved = []
    dialog = _BindingDialog(root, "FIXTURE", "Test phone", None, [], lambda binding, _: saved.append(binding), lambda _: picked)
    dialog._use_saved_proxy()
    assert saved == []
    dialog._save()
    assert saved[0].mode == "http_proxy"
    assert saved[0].endpoint == "proxy.example.test:3128"


    with patch("desktop.vault_view._VaultPicker") as picker:
        picker.return_value.result = vless.id
        picked_vless = choose_vless_proxy(root, store)
        assert picker.call_args.args[1] == [vless]
    dialog = _BindingDialog(root, "FIXTURE", "Test phone", None, [], lambda binding, _: saved.append(binding), get_saved_vless=lambda _: picked_vless)
    dialog._use_saved_vless()
    assert len(saved) == 1
    dialog._save()
    assert saved[1].mode == "vless_cascade"
    assert saved[1].vless_uri == vless.proxy_url


def test_vault_picker_returns_only_account_id_and_usb_dialog_only_fills_field(store, tk_root):
    root = tk_root
    google = store.save("google", title="First", login="user@example.test", password="example-pass")
    youtube = store.save("youtube", title="Second", login="user@example.test")
    proxy = store.save(PROXY, title="Proxy", proxy_url="http://proxy.example.test:3128")
    with patch("desktop.vault_view._VaultPicker") as picker:
        picker.return_value.result = youtube.id
        assert choose_account(root, store) == youtube.id
        assert picker.call_args.args[1] == [google, youtube]

    profiles = Mock()
    profiles.saved_proxy_profiles.return_value = {"Local": "other.example.test:8080"}
    run = Mock(return_value=[])
    with patch.object(USBProxyDialog, "_start") as action:
        dialog = USBProxyDialog(
            root, [("FIXTURE", "Test phone")], run,
            profiles=profiles, get_saved_proxy=lambda parent: choose_http_proxy(parent, store),
        )
        action.reset_mock()
        dialog._saved_profile.set("Local")
        with patch("desktop.vault_view._VaultPicker") as picker:
            picker.return_value.result = proxy.id
            button = next(widget for widget in dialog._controls
                          if isinstance(widget, tk.ttk.Button) and widget.cget("text") == "Из Хранилища…")
            button.invoke()
        assert dialog.entry.get() == "proxy.example.test:3128"
        assert dialog._saved_profile.get() == ""
        action.assert_not_called()
        run.assert_not_called()
        dialog.destroy()


def test_vault_aqua_clipboard_respects_selection_and_mask(store, tk_root):
    root = tk_root
    if root.tk.call("tk", "windowingsystem") != "aqua":
        pytest.skip("macOS shortcut")
    # Keep the system clipboard untouched while testing actual Tk key events.
    root.tk.call("rename", "clipboard", "::VaultTestClipboard")
    root.tk.call("proc", "clipboard", "action args", "if {$action eq {append}} {set ::vault_test_copied [lindex $args end]}")
    root.tk.call("rename", "::tk::GetSelection", "::tk::VaultTestGetSelection")
    root.tk.call("proc", "::tk::GetSelection", "args", "return {Тестовое значение}")
    root.deiconify()
    record = store.save("google", title="Fixture", login="who@example.test", password="old")
    view = VaultView(root, store=store)
    view.pack()
    dialog = _EntryDialog(view, store, "google", previous=record, on_saved=lambda _: None)
    root.update()

    password = dialog._inputs["password"]
    assert password.cget("show") == ""
    dialog._visibility_button.invoke()
    password.focus_force()
    password.selection_range(0, tk.END)
    password.event_generate("<Command-v>")
    assert password.get() == "Тестовое значение"
    password.selection_range(0, tk.END)
    password.event_generate("<Command-c>")
    assert not int(root.tk.call("info", "exists", "vault_test_copied"))
    dialog._visibility_button.invoke()
    password.event_generate("<Command-c>")
    assert root.getvar("vault_test_copied") == "Тестовое значение"

    dialog._notes.focus_force()
    dialog._notes.event_generate("<Command-v>")
    assert dialog._notes.get("1.0", "end-1c") == "Тестовое значение"
    dialog.destroy()

    view.folders.selection_set("google")
    view.activate()
    root.update()
    view.refresh(record.id)
    root.update()
    view.details.focus_force()
    view.details.tag_add("sel", "2.0", "2.end")
    view.details.event_generate("<Command-c>")
    assert root.getvar("vault_test_copied") == record.login
