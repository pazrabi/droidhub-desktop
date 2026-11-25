"""
Тесты для панели визуального управления автопилотом (desktop/autopilot_panel.py).
"""

from __future__ import annotations

import asyncio
import tkinter as tk
from unittest.mock import AsyncMock, MagicMock, patch
import pytest

from desktop.adb_client import DeviceInfo
from desktop.autopilot_panel import AutopilotPanel, LocalUsbDeviceDriver


def can_init_tk() -> bool:
    try:
        root = tk.Tk()
        root.destroy()
        return True
    except Exception:
        return False


@pytest.fixture
def tk_root():
    if not can_init_tk():
        pytest.skip("Headless environment")
    root = tk.Tk()
    root.withdraw()
    yield root
    try:
        root.destroy()
    except Exception:
        pass


def test_autopilot_panel_init_and_defaults(tk_root):
    mock_adb = MagicMock()
    mock_adb.list_devices.return_value = []

    panel = AutopilotPanel(tk_root, adb_client=mock_adb)
    assert panel.var_platform.get() == "youtube"
    assert panel.var_url.get() == ""
    assert panel.var_duration.get() == 35
    assert panel.var_like_prob.get() == 30
    assert panel.var_use_jitter.get() is True
    assert panel.var_organic_warmup.get() is True
    assert panel.var_check_captcha.get() is True
    assert panel.var_user_id.get() == 0
    assert panel._is_running is False


def test_autopilot_slider_callbacks(tk_root):
    panel = AutopilotPanel(tk_root)
    panel._on_dur_change(40)
    assert "40 сек" in panel.lbl_dur_val.cget("text")
    assert "30–52 сек" in panel.lbl_dur_val.cget("text")

    panel._on_like_change(75)
    assert "75%" in panel.lbl_like_val.cget("text")


def test_autopilot_refresh_devices_and_selection(tk_root):
    dev1 = DeviceInfo(serial="usb_device_1", state="device", state_display="Готово", is_network=False, connection_type="USB", is_ready=True)
    dev2 = DeviceInfo(serial="usb_device_2", state="device", state_display="Готово", is_network=False, connection_type="USB", is_ready=True)
    mock_get_devs = MagicMock(return_value=[dev1, dev2])

    panel = AutopilotPanel(tk_root, get_devices_fn=mock_get_devs)
    assert len(panel.device_check_vars) == 2
    assert "usb_device_1" in panel.device_check_vars
    assert "usb_device_2" in panel.device_check_vars
    assert panel.device_check_vars["usb_device_1"].get() is False

    # Test deselect all
    panel._deselect_all_devices()
    assert panel.device_check_vars["usb_device_1"].get() is False
    assert panel.device_check_vars["usb_device_2"].get() is False

    # Test select all
    panel._select_all_devices()
    assert panel.device_check_vars["usb_device_1"].get() is True
    assert panel.device_check_vars["usb_device_2"].get() is True

    panel.device_check_vars["usb_device_2"].set(False)
    panel.refresh_devices()
    assert panel.device_check_vars["usb_device_1"].get() is True
    assert panel.device_check_vars["usb_device_2"].get() is False
    mock_get_devs.return_value = []
    panel.refresh_devices()
    assert not panel.device_check_vars


def test_autopilot_validation_empty_url(tk_root):
    panel = AutopilotPanel(tk_root)
    panel.var_url.set("")
    with patch("tkinter.messagebox.showwarning") as mock_warn:
        panel._on_start_campaign()
        mock_warn.assert_called_once()
        assert panel._is_running is False


def test_autopilot_validation_no_devices(tk_root):
    panel = AutopilotPanel(tk_root)
    panel.var_url.set("https://youtube.com/shorts/test1234")
    panel.device_check_vars.clear()
    with patch("tkinter.messagebox.showwarning") as mock_warn:
        panel._on_start_campaign()
        mock_warn.assert_called_once()
        assert panel._is_running is False


def test_autopilot_start_stop_campaign_flow(tk_root):
    dev = DeviceInfo(serial="usb_phone_123", state="device", state_display="Готово", is_network=False, connection_type="USB", is_ready=True)
    panel = AutopilotPanel(tk_root, get_devices_fn=lambda: [dev])
    panel.var_url.set("https://youtube.com/shorts/abc12345")
    panel._select_all_devices()

    with patch("threading.Thread.start") as mock_thread_start:
        panel._on_start_campaign()
        assert panel._is_running is True
        assert mock_thread_start.called
        assert panel.tree.exists("usb_phone_123")

        # Stop campaign
        panel._on_stop_campaign()
        assert panel._stop_event.is_set()

        # Finish callback
        panel._on_campaign_finished(success=1, likes=1, captchas=0)
        assert panel._is_running is False
        assert "Успешно: 1" in panel.lbl_stat_success.cget("text")


@pytest.mark.asyncio
async def test_local_usb_device_driver_commands():
    driver = LocalUsbDeviceDriver(serial="test_serial_1", adb_path="adb")
    with patch.object(driver, "shell", new_callable=AsyncMock) as mock_shell:
        await driver.tap(100, 200)
        mock_shell.assert_called_once_with("input tap 100 200")

        mock_shell.reset_mock()
        await driver.swipe(10, 20, 30, 40, 500)
        mock_shell.assert_called_once_with("input swipe 10 20 30 40 500")

        mock_shell.reset_mock()
        await driver.press_key("KEYCODE_BACK")
        mock_shell.assert_called_once_with("input keyevent KEYCODE_BACK")

        mock_shell.reset_mock()
        await driver.open_url("https://youtube.com/shorts/xyz", package="com.google.android.youtube", user_id=10)
        mock_shell.assert_called_once_with("am start --user 10 -a android.intent.action.VIEW -d https://youtube.com/shorts/xyz com.google.android.youtube")
