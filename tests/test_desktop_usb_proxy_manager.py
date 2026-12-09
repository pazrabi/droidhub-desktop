"""
Тесты для менеджера прокси-туннелей USB (desktop/usb_proxy_manager.py).
"""

from unittest.mock import MagicMock, patch
import pytest

from desktop.process_flags import NO_CONSOLE
from desktop.usb_proxy_manager import UsbProxyManager, UsbProxyTunnelError


@pytest.fixture
def proxy_mgr():
    mgr = UsbProxyManager(base_local_port=21081, gost_binary_path="/mock/gost", adb_path="/mock/adb")
    return mgr


def test_port_allocation(proxy_mgr):
    with patch.object(proxy_mgr, "_is_port_in_use", return_value=False):
        p1 = proxy_mgr._get_free_local_port()
        assert p1 == 21081

        proxy_mgr.active_tunnels["dev1"] = {"local_port": 21081, "process": None}
        p2 = proxy_mgr._get_free_local_port()
        assert p2 == 21082


def test_attach_and_detach_proxy(proxy_mgr):
    with patch.object(proxy_mgr, "_is_port_in_use", return_value=False), \
         patch("subprocess.Popen") as mock_popen, \
         patch("subprocess.run") as mock_run:

        mock_proc = MagicMock()
        mock_popen.return_value = mock_proc

        mock_res = MagicMock()
        mock_res.returncode = 0
        mock_run.return_value = mock_res

        port = proxy_mgr.attach_proxy("serial123", "socks5://user:pass@1.2.3.4:1080")
        assert port == 21081
        assert "serial123" in proxy_mgr.active_tunnels

        # Проверяем вызовы Popen (gost) и run (adb reverse)
        mock_popen.assert_called_once()
        mock_run.assert_called_once_with(
            ["/mock/adb", "-s", "serial123", "reverse", "tcp:1080", "tcp:21081"],
            capture_output=True,
            text=True,
            timeout=5.0,
            check=False,
            **NO_CONSOLE,
        )

        # Отключение
        proxy_mgr.detach_proxy("serial123")
        assert "serial123" not in proxy_mgr.active_tunnels
        mock_proc.terminate.assert_called_once()


def test_verify_device_ip(proxy_mgr):
    with patch("subprocess.run") as mock_run:
        mock_res = MagicMock()
        mock_res.returncode = 0
        mock_res.stdout = "198.51.100.42\n"
        mock_run.return_value = mock_res

        ip = proxy_mgr.verify_device_ip("serial123")
        assert ip == "198.51.100.42"
