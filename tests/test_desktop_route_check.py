from dataclasses import replace
from datetime import datetime, timezone
import gc
import shlex
import ssl
import subprocess
from threading import Event, Thread
from types import SimpleNamespace

import pytest

from desktop.route_check import RouteCheckError, RouteCheckResult, parse_route_ticket, verify_android_route
from scripts.desktop_route_probe import RouteProbe, _ProbeHTTPServer
from tests.test_desktop_route_probe import _make_cert
from tests.test_desktop_usb_proxy import phone


_PROBE, _STATUS = "a" * 48, "b" * 48
_TICKET = f"https://example.test:8443/probe/{_PROBE}#{_STATUS}"


def _status(**values):
    return {"probe": _PROBE, **values}


def _observation(**overrides):
    return {
        "state": "observed",
        "source_ip": "2001:db8::1",
        "observed_at": "2026-11-25T10:00:00+00:00",
        "scope": "one_time_https_request",
        **overrides,
    }


def _adb(*inventories):
    snapshots = iter(inventories)
    return SimpleNamespace(adb_path="/fake/adb", list_devices=lambda: next(snapshots))


@pytest.mark.parametrize(
    "bad",
    [
        _TICKET.replace("https:", "http:"),
        _TICKET.replace("https://", "https://user@"),
        _TICKET.replace("example.test", "example.test\\local"),
        _TICKET.replace(":8443", ":0"),
        _TICKET.replace(":8443", ":65536"),
        _TICKET.replace("example.test", "[2001:db8::1]extra"),
        _TICKET.replace("#", "?#"),
        _TICKET.replace(_STATUS, _PROBE),
        _TICKET.replace(_STATUS, "b" * 47),
        _TICKET.replace("/probe/", "/result/"),
    ],
)
def test_route_ticket_rejects_unsafe_or_ambiguous_input(bad):
    with pytest.raises(RouteCheckError) as error:
        parse_route_ticket(bad)
    assert _STATUS not in str(error.value)


def test_ticket_excludes_status_key_from_browser_url_and_repr():
    ticket = parse_route_ticket(_TICKET.replace("example.test", "[2001:db8::2]"))
    assert ticket.browser_url == f"https://[2001:db8::2]:8443/probe/{_PROBE}"
    assert _STATUS not in ticket.browser_url and _STATUS not in repr(ticket)


def test_route_check_pins_transport_and_rechecks_identity_after_observation(monkeypatch):
    target = phone()
    replacement = replace(target, transport_id="12")
    adb = _adb([target], [target], [replacement])
    requests = []

    def status(ticket, method, *_args):
        requests.append(method)
        return _status(state="pending") if method == "POST" else _status(**_observation())

    commands = []
    monkeypatch.setattr("desktop.route_check._read_status", status)
    monkeypatch.setattr("desktop.route_check._launch_browser", lambda adb, transport, url, timeout: commands.append((transport, url)))
    result = verify_android_route(adb, target.serial, _TICKET, cancelled=Event())
    assert requests == ["POST", "GET"]
    assert commands == [("11", f"https://example.test:8443/probe/{_PROBE}")]
    assert result.source_ip is None and "изменилось" in result.message


def test_claim_failure_and_cancel_do_not_open_browser(monkeypatch):
    target = phone()
    cancel = Event()
    def claim(*_args):
        cancel.set()
        raise RouteCheckError("Билет уже использован.")

    monkeypatch.setattr("desktop.route_check._read_status", claim)

    def unexpected(*_args):
        pytest.fail("Browser was launched after reject")

    monkeypatch.setattr("desktop.route_check._launch_browser", unexpected)
    result = verify_android_route(_adb([target]), target.serial, _TICKET, cancelled=cancel)
    assert result == RouteCheckResult(target.serial, "Проверка отменена.")
    result = verify_android_route(_adb(), target.serial, _TICKET, cancelled=cancel)
    assert result == RouteCheckResult(target.serial, "Проверка отменена.")


def test_observation_with_wrong_scope_cannot_confirm_route(monkeypatch):
    target = phone()
    monkeypatch.setattr(
        "desktop.route_check._read_status",
        lambda _ticket, method, *_args: (
            _status(state="pending") if method == "POST" else _status(**_observation(scope="other"))
        ),
    )
    monkeypatch.setattr("desktop.route_check._launch_browser", lambda *_args: None)
    result = verify_android_route(_adb([target], [target], [target]), target.serial, _TICKET, cancelled=Event())
    assert result.source_ip is None and "неполное" in result.message


def test_dialog_shows_route_only_for_selected_phone(tmp_path):
    from time import monotonic, sleep
    import tkinter as tk
    from unittest.mock import patch

    from desktop.network_profiles import NetworkProfiles, NetworkResult
    from desktop.proxy_dialog import USBProxyDialog

    try:
        root = tk.Tk()
    except tk.TclError as exc:
        pytest.skip(f"Графическая сессия Tk недоступна: {exc}")

    def drain(dialog):
        deadline = monotonic() + 2
        while dialog._action is not None and monotonic() < deadline:
            root.update()
            sleep(0.01)
        assert dialog._action is None

    calls = []

    def verify(serial, value, *, cancelled):
        calls.append(serial)
        assert value == _TICKET and not cancelled.is_set()
        return RouteCheckResult(serial, "Запрос подтверждён.", "192.0.2.1", datetime.now(timezone.utc))

    root.withdraw()
    dialog = None
    try:
        targets = [("USB_A", "Phone A"), ("USB_B", "Phone B")]

        def run(action, *_args, **_kwargs):
            status = "read" if action == "read" else "cleared"
            return [NetworkResult(serial, True, "", status) for serial, _ in targets]

        dialog = USBProxyDialog(
            root, targets, run,
            profiles=NetworkProfiles(SimpleNamespace(), tmp_path / "profiles.db"), verify_route=verify,
        )
        drain(dialog)
        dialog.tree.selection_set("USB_B")
        with patch("desktop.proxy_dialog.simpledialog.askstring", return_value=_TICKET):
            dialog._start("route")
        drain(dialog)
        assert calls == ["USB_B"]
        assert "192.0.2.1" in dialog._route_summary.cget("text")
        dialog.tree.selection_set("USB_A")
        dialog._show_target_summary()
        assert "не проверен" in dialog._route_summary.cget("text")
        with patch("desktop.proxy_dialog.messagebox.askyesno", return_value=True):
            dialog._start("clear")
        drain(dialog)
        dialog.tree.selection_set("USB_B")
        dialog._show_target_summary()
        assert "не проверен" in dialog._route_summary.cget("text")
    finally:
        root.destroy()
        del dialog, root
        gc.collect()  # Освобождаем Tk-объекты до запуска TLS-потока следующего теста.


def test_desktop_handshake_round_trip_with_tls_and_fake_android(tmp_path, monkeypatch):
    pem, _key, tls, opener = _make_cert(tmp_path)
    client_context = ssl.create_default_context(cafile=str(pem))
    probe = RouteProbe(10, require_claim=True)
    device = phone()
    calls = []

    def send_browser_intent(argv, **_kwargs):
        assert argv[:7] == ["/fake/adb", "-t", "11", "shell", "am", "start", "-W"]
        url, = shlex.split(argv[-1])
        assert probe.status_key not in " ".join(argv)
        calls.append(url)
        with opener.open(url, timeout=2) as response:
            assert response.status == 200
        return subprocess.CompletedProcess(argv, 0, b"Status: ok\n", b"")

    with _ProbeHTTPServer(("127.0.0.1", 0), tls, probe) as server:
        origin = f"https://localhost:{server.server_port}"
        ticket = f"{origin}{probe.path}#{probe.status_key}"
        worker = Thread(target=server.serve_forever)
        worker.start()
        try:
            monkeypatch.setattr("desktop.route_check.subprocess.run", send_browser_intent)
            untrusted = verify_android_route(
                _adb([device]), device.serial, ticket, cancelled=Event(), timeout=5,
            )
            assert untrusted.source_ip is None and "сертификат" in untrusted.message
            assert calls == []

            result = verify_android_route(
                _adb([device], [device], [device]), device.serial, ticket,
                cancelled=Event(), ssl_context=client_context, timeout=5,
            )
            assert result.source_ip == "127.0.0.1"
            assert result.observed_at is not None
            assert calls == [origin + probe.path]

            used = verify_android_route(
                _adb([device]), device.serial, ticket,
                cancelled=Event(), ssl_context=client_context, timeout=5,
            )
            assert used.source_ip is None and "уже использован" in used.message
            assert len(calls) == 1
        finally:
            server.shutdown()
            worker.join()
