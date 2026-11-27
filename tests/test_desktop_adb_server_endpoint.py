import socket
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

import pytest

from desktop.adb_server_endpoint import local_adb_tcp_endpoint, local_adb_unix_socket_path
from desktop.adb_server_instance import _macos_listener_pids, local_adb_server_instance


@pytest.mark.parametrize(("env", "expected"), [
    ({}, ("127.0.0.1", 5037)),
    ({"ANDROID_ADB_SERVER_PORT": "45037"}, ("127.0.0.1", 45037)),
    ({"ANDROID_ADB_SERVER_ADDRESS": "127.0.0.2"}, ("127.0.0.2", 5037)),
    ({"ANDROID_ADB_SERVER_ADDRESS": "[::1]", "ANDROID_ADB_SERVER_PORT": "55037"}, ("::1", 55037)),
    ({"ADB_SERVER_SOCKET": "tcp:45037"}, ("127.0.0.1", 45037)),
    ({"ADB_SERVER_SOCKET": "tcp:localhost:45037"}, ("127.0.0.1", 45037)),
    ({"ADB_SERVER_SOCKET": "tcp:[0:0:0:0:0:0:0:1]:45037"}, ("::1", 45037)),
    ({"ADB_SERVER_SOCKET": "tcp:45037", "ANDROID_ADB_SERVER_ADDRESS": "not-local"}, ("127.0.0.1", 45037)),
    ({"ADB_SERVER_SOCKET": "", "ANDROID_ADB_SERVER_PORT": "45037"}, None),
    ({"ADB_SERVER_SOCKET": "localfilesystem:/tmp/adb.sock"}, None),
    ({"ADB_SERVER_SOCKET": "tcp:192.0.2.1:45037"}, None),
    ({"ADB_SERVER_SOCKET": "tcp:::1:45037"}, None),
    ({"ADB_SERVER_SOCKET": "tcp:localhost:65536"}, None),
    ({"ANDROID_ADB_SERVER_PORT": "-1"}, None),
])
def test_resolves_only_unambiguous_loopback_tcp_env(monkeypatch, env, expected):
    monkeypatch.setattr("desktop.adb_server_endpoint.os.environ", env)
    assert local_adb_tcp_endpoint() == expected


@pytest.mark.parametrize(("spec", "expected"), [
    ("localfilesystem:/tmp/adb.sock", "/tmp/adb.sock"),
    ("local:/tmp/adb.sock", "/tmp/adb.sock"),
    ("localfilesystem:relative.sock", None),
    ("localfilesystem:", None),
    ("localabstract:adb", None),
    ("localreserved:/tmp/adb.sock", None),
    ("tcp:5037", None),
    ("", None),
])
def test_resolves_absolute_unix_socket_env(monkeypatch, spec, expected):
    monkeypatch.setenv("ADB_SERVER_SOCKET", spec)
    monkeypatch.setenv("ANDROID_ADB_SERVER_PORT", "55037")
    assert local_adb_unix_socket_path() == expected


@pytest.mark.skipif(sys.platform != "darwin", reason="Darwin peer credentials")
def test_macos_unix_instance_tracks_the_listener_at_the_configured_path(monkeypatch):
    with TemporaryDirectory(dir="/tmp") as directory:
        path = Path(directory) / "adb.sock"
        monkeypatch.setenv("ADB_SERVER_SOCKET", f"localfilesystem:{path}")
        assert local_adb_server_instance() is None
        path.touch()
        assert local_adb_server_instance() is None
        path.unlink()

        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
            listener.bind(str(path))
            listener.listen(4)
            first = local_adb_server_instance(timeout=2)
            assert first is not None
            monkeypatch.setenv("ADB_SERVER_SOCKET", f"local:{path}")
            assert local_adb_server_instance(timeout=2) == first
            path.rename(path.with_name("previous.sock"))

            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as replacement:
                replacement.bind(str(path))
                replacement.listen(4)
                second = local_adb_server_instance(timeout=2)
                assert second is not None and second != first

        assert local_adb_server_instance() is None


def test_macos_listener_filters_address_and_family():
    output = (
        "p100\nf11\ntIPv4\nn127.0.0.1:55037\nf12\ntIPv6\nn[::1]:55037\n"
        "p200\nf31\ntIPv4\nn127.0.0.2:55037\n"
        "p300\nf13\ntIPv6\nn*:55037\n"
        "p400\nf22\ntIPv4\nn192.0.2.1:55037\n"
    )
    assert _macos_listener_pids(output, "127.0.0.1", 55037) == {"100"}
    assert _macos_listener_pids(output, "127.0.0.2", 55037) == {"200"}
    assert _macos_listener_pids(output, "::1", 55037) == {"100", "300"}
    assert _macos_listener_pids(output, "127.0.0.1", 5037) == set()
