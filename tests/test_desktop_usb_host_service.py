"""
Тесты для постоянного автономного USB-хоста (desktop/usb_host_service.py).
"""

from pathlib import Path
from unittest.mock import MagicMock, patch
import pytest

from desktop.usb_host_service import (
    UsbHostDaemon,
    generate_launchd_plist,
    get_default_config,
    load_config,
    save_config,
)


def test_config_lifecycle(tmp_path: Path):
    cfg_file = tmp_path / "test_config.json"
    initial = get_default_config()
    initial["server_url"] = "https://hub.example.com"
    initial["bridge_token"] = "secret-token-123"

    save_config(initial, cfg_file)
    assert cfg_file.is_file()

    loaded = load_config(cfg_file)
    assert loaded["server_url"] == "https://hub.example.com"
    assert loaded["bridge_token"] == "secret-token-123"
    assert loaded["read_battery"] is True


def test_generate_launchd_plist():
    plist = generate_launchd_plist("/usr/bin/python3", ["-m", "desktop.usb_host_service", "run"])
    assert "com.droidhub.usb-host" in plist
    assert "/usr/bin/python3" in plist
    assert "-m" in plist
    assert "desktop.usb_host_service" in plist
    assert "RunAtLoad" in plist
    assert "KeepAlive" in plist


def test_daemon_init_and_stop():
    with patch("desktop.usb_host_service.find_adb") as mock_find_adb:
        mock_adb = MagicMock()
        mock_adb.path = "/mock/adb"
        mock_find_adb.return_value = mock_adb

        with patch("desktop.usb_host_service.LinkRegistry") as mock_registry_cls:
            daemon = UsbHostDaemon(
                "https://hub.example.com",
                "secret-token",
                read_battery=True,
                control_screen=True,
            )
            assert daemon.server_url == "https://hub.example.com"
            assert daemon.bridge_token == "secret-token"
            assert not daemon.stop_event.is_set()

            daemon.stop()
            assert daemon.stop_event.is_set()
