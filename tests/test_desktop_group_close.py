from unittest.mock import MagicMock, patch

from desktop.ui import DesktopApp


def test_group_close_cancels_requested_launches_before_stopping_windows():
    app = DesktopApp.__new__(DesktopApp)
    app._is_closing = False
    app._pending_scrcpy = ["queued", "untouched"]
    app.controller = MagicMock()
    app._preview_worker = MagicMock()
    app.preview_grid = MagicMock()
    app.status_msg_label = MagicMock()
    app.trigger_refresh = MagicMock()
    active = {"visible", "hidden"}
    app.controller.scrcpy_manager.get_active_serials.side_effect = active.copy

    def stop(serial):
        assert app._pending_scrcpy == ["untouched"]
        active.remove(serial)
        return True, ""

    app.controller.stop_device_scrcpy.side_effect = stop
    app._close_preview_devices(["queued", "visible", "visible", "stale"])

    app.controller.stop_device_scrcpy.assert_called_once_with("visible")
    app.preview_grid.set_closeable_serials.assert_called_once_with({"hidden", "untouched"})
    app._preview_worker.set_scrcpy_windows.assert_called_once_with({"hidden", "untouched"})
    assert "Отменено запусков: 1" in app.status_msg_label.config.call_args.kwargs["text"]


def test_group_close_reports_failure_and_keeps_failed_session_closeable():
    app = DesktopApp.__new__(DesktopApp)
    app._is_closing = False
    app._pending_scrcpy = []
    app.controller = MagicMock()
    app.controller.scrcpy_manager.get_active_serials.return_value = {"visible"}
    app.controller.stop_device_scrcpy.return_value = False, "Окно не ответило"
    app._preview_worker = None
    app.preview_grid = MagicMock()
    app.status_msg_label = MagicMock()
    app.trigger_refresh = MagicMock()
    app.root = MagicMock()

    with patch("desktop.ui.messagebox.showwarning") as warn:
        app._close_preview_devices([])
        app.trigger_refresh.assert_not_called()
        app._close_preview_devices(["visible"])
        warn.assert_called_once_with("Остановка scrcpy", "Окно не ответило", parent=app.root)

    app.preview_grid.set_closeable_serials.assert_called_once_with({"visible"})
