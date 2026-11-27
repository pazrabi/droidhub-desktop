from contextlib import contextmanager
from io import BytesIO
import socket
import subprocess
import sys
from unittest.mock import MagicMock, patch

import pytest

from desktop.adb_server_instance import local_adb_server_instance
from desktop.windows_adb_listener import read_windows_listener_instance
from desktop.windows_adb import read_local_transport_types


def test_reads_first_typed_adb_snapshot(monkeypatch):
    monkeypatch.setattr("desktop.adb_server_endpoint.os.environ", {})
    snapshot = (
        b'device {\n  serial: "USB_A"\n  connection_type: USB\n  transport_id: 5\n}\n'
        b'device {\n  serial: "REMOTE"\n  connection_type: SOCKET\n  transport_id: 7\n}\n'
    )
    frame = b"OKAY" + f"{len(snapshot):04x}".encode() + snapshot
    with patch("desktop.windows_adb.socket.create_connection") as connect:
        conn = connect.return_value.__enter__.return_value
        conn.recv.side_effect = BytesIO(frame + b"0000").read
        assert read_local_transport_types() == {("USB_A", "5"): "USB", ("REMOTE", "7"): "SOCKET"}
    conn.sendall.assert_called_once_with(b"001dhost:track-devices-proto-text")


@pytest.mark.parametrize("frame", [b"", b"FAIL0004", b"OKAYffffshort", b"OKAY-001"])
def test_does_not_use_malformed_or_truncated_snapshot(frame, monkeypatch):
    monkeypatch.setattr("desktop.adb_server_endpoint.os.environ", {})
    conn = MagicMock()
    conn.recv.side_effect = BytesIO(frame).read
    with patch("desktop.windows_adb.socket.create_connection") as connect:
        connect.return_value.__enter__.return_value = conn
        assert not read_local_transport_types()


def test_does_not_query_a_remote_adb_server_for_usb_classification(monkeypatch):
    monkeypatch.setenv("ADB_SERVER_SOCKET", "tcp:192.0.2.1:5038")
    with patch("desktop.windows_adb.socket.create_connection") as connect:
        assert not read_local_transport_types()
        connect.assert_not_called()


def test_queries_the_configured_ipv6_loopback_instead_of_default_adb(monkeypatch):
    monkeypatch.setattr("desktop.adb_server_endpoint.os.environ", {"ADB_SERVER_SOCKET": "tcp:[::1]:55037"})
    with patch("desktop.windows_adb.socket.create_connection") as connect:
        conn = connect.return_value.__enter__.return_value
        conn.recv.side_effect = BytesIO(b"OKAY0000").read
        assert read_local_transport_types() == {}
        assert connect.call_args.args == (("::1", 55037),)


def test_partial_reads_share_one_deadline(monkeypatch):
    monkeypatch.setattr("desktop.adb_server_endpoint.os.environ", {})
    clock = iter((0.0, 0.1, 0.2, 0.7, 1.1))
    monkeypatch.setattr("desktop.windows_adb.monotonic", lambda: next(clock))
    with patch("desktop.windows_adb.socket.create_connection") as connect:
        conn = connect.return_value.__enter__.return_value
        conn.recv.return_value = b"OK"
        assert read_local_transport_types(timeout=1.0) == {}
        conn.recv.assert_called_once_with(8)


def test_windows_adb_instance_is_sensitive_to_process_creation_time(monkeypatch):
    monkeypatch.setattr("desktop.adb_server_instance.sys.platform", "win32")
    monkeypatch.setattr("desktop.adb_server_instance.os.environ", {})
    with patch("desktop.windows_adb_listener.read_windows_listener_instance") as read:
        read.side_effect = [(42, 100), (42, 100), (42, 101), None]
        original = local_adb_server_instance()
        assert original and len(original) == 64
        assert local_adb_server_instance() == original
        assert local_adb_server_instance() != original
        assert local_adb_server_instance() is None
        monkeypatch.setenv("ADB_SERVER_SOCKET", "tcp:192.0.2.1:5038")
        assert local_adb_server_instance() is None
        assert read.call_count == 4
        monkeypatch.setenv("ADB_SERVER_SOCKET", "tcp:127.0.0.1:5038")
        read.side_effect = [(42, 100)]
        assert local_adb_server_instance() != original
        read.assert_called_with("127.0.0.1", 5038, 0.5)


@contextmanager
def _loopback_listener(host: str, port: int):
    code = """
import socket
import sys
host, port = sys.argv[1], int(sys.argv[2])
family = socket.AF_INET6 if ":" in host else socket.AF_INET
with socket.socket(family, socket.SOCK_STREAM) as server:
    server.bind((host, port))
    server.listen()
    print(server.getsockname()[1], flush=True)
    sys.stdin.read()
"""
    with subprocess.Popen(
        [sys.executable, "-u", "-c", code, host, str(port)],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    ) as child:
        try:
            output = child.stdout.readline().strip()
            assert output.isdecimal(), child.stderr.read()
            yield child.pid, int(output)
        finally:
            child.stdin.close()
            try:
                child.wait(timeout=10)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()


@pytest.mark.skipif(sys.platform != "win32", reason="Native Windows IP Helper API")
@pytest.mark.parametrize("host", ["127.0.0.1", "::1"])
def test_native_listener_recognizes_replacement_on_same_port(host):
    if host == "::1" and not socket.has_ipv6:
        pytest.skip("IPv6 unavailable")
    with _loopback_listener(host, 0) as (pid, port):
        first = read_windows_listener_instance(host, port, timeout=2)
        assert first is not None and first[0] == pid
        assert read_windows_listener_instance(host, port, timeout=2) == first
    assert read_windows_listener_instance(host, port, timeout=2) is None
    with _loopback_listener(host, port) as (replacement_pid, _):
        replacement = read_windows_listener_instance(host, port, timeout=2)
        assert replacement is not None and replacement[0] == replacement_pid
        assert replacement != first
