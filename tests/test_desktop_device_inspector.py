"""
Тесты для инспектора прямого подключения scrcpy и мультиэкранного режима (desktop/device_inspector.py).
"""

from queue import SimpleQueue
import socket
import struct
import threading
import tkinter as tk
from types import SimpleNamespace
from unittest.mock import MagicMock, patch

from PIL import Image
import pytest

from desktop.device_inspector import (
    DeviceInspectorPanel,
    DeviceScreenSlot,
    InteractiveStreamWorker,
    MAX_INSPECTOR_DEVICES,
)
from desktop.edit_shortcuts import bind_edit_shortcuts


def test_inspector_init_and_state():
    mock_root = MagicMock()
    mock_adb = MagicMock()
    mock_scrcpy = MagicMock()

    with patch("tkinter.ttk.Frame.__init__", return_value=None), \
         patch("tkinter.BooleanVar"), \
         patch("desktop.device_inspector.DeviceInspectorPanel._create_widgets"):
        panel = DeviceInspectorPanel(mock_root, adb_client=mock_adb, scrcpy_manager=mock_scrcpy)
        assert panel.adb_client == mock_adb
        assert panel.scrcpy_manager == mock_scrcpy
        assert panel.current_serial is None
        assert panel.embedded_mode is True
        assert panel.slots == {}
        assert panel.active_serial is None


def test_inspector_start_multi_devices_embedded():
    mock_root = MagicMock()
    mock_adb = MagicMock()
    mock_scrcpy = MagicMock()

    with patch("tkinter.ttk.Frame.__init__", return_value=None), \
         patch("tkinter.BooleanVar"), \
         patch("desktop.device_inspector.DeviceInspectorPanel._create_widgets"), \
         patch.object(DeviceInspectorPanel, "_update_save_frame_button"), \
         patch("desktop.device_screen_slot.find_preview_server", return_value=MagicMock(is_file=lambda: True)), \
         patch.object(DeviceScreenSlot, "__init__", return_value=None), \
         patch.object(DeviceScreenSlot, "pack"), \
         patch.object(DeviceScreenSlot, "start_stream") as mock_start_stream, \
         patch.object(DeviceScreenSlot, "stop_stream") as mock_stop_stream, \
         patch.object(DeviceScreenSlot, "destroy"):

        panel = DeviceInspectorPanel(mock_root, adb_client=mock_adb, scrcpy_manager=mock_scrcpy)
        panel.screens_container = MagicMock()
        panel.lbl_title = MagicMock()
        panel.lbl_status = MagicMock()
        panel.lbl_active_device = MagicMock()
        panel.btn_mode = MagicMock()

        # Open 2 devices
        panel.set_devices([("dev_1", "Phone 1"), ("dev_2", "Phone 2")])
        assert len(panel.slots) == 2
        assert panel.active_serial == "dev_1"
        assert mock_start_stream.call_count == 2

        # Stop
        panel.stop()
        assert len(panel.slots) == 0
        assert mock_stop_stream.call_count == 2


def test_inspector_max_devices_cap():
    mock_root = MagicMock()
    mock_adb = MagicMock()
    mock_scrcpy = MagicMock()

    with patch("tkinter.ttk.Frame.__init__", return_value=None), \
         patch("tkinter.BooleanVar"), \
         patch("desktop.device_inspector.DeviceInspectorPanel._create_widgets"), \
         patch.object(DeviceInspectorPanel, "_update_save_frame_button"), \
         patch.object(DeviceScreenSlot, "__init__", return_value=None), \
         patch.object(DeviceScreenSlot, "pack"), \
         patch.object(DeviceScreenSlot, "start_stream"):

        panel = DeviceInspectorPanel(mock_root, adb_client=mock_adb, scrcpy_manager=mock_scrcpy)
        panel.screens_container = MagicMock()
        panel.lbl_title = MagicMock()
        panel.lbl_status = MagicMock()
        panel.lbl_active_device = MagicMock()
        panel.btn_mode = MagicMock()

        # Try to open 5 devices
        devs = [("s1", "P1"), ("s2", "P2"), ("s3", "P3"), ("s4", "P4"), ("s5", "P5")]
        panel.set_devices(devs)
        assert len(panel.slots) == MAX_INSPECTOR_DEVICES  # capped to 3


def test_inspector_scroll_packet():
    mock_frame_cb = MagicMock()
    mock_status_cb = MagicMock()
    worker = InteractiveStreamWorker(
        adb_path="adb",
        serial="serial_123",
        server_path=MagicMock(),
        on_frame=mock_frame_cb,
        on_status=mock_status_cb,
    )

    mock_sock = MagicMock()
    worker._s_ctrl = mock_sock

    # Test send_scroll
    worker.send_scroll(100, 200, 1080, 2400, hscroll=0.5, vscroll=-0.8)
    mock_sock.sendall.assert_called_once()
    packet = mock_sock.sendall.call_args[0][0]
    assert len(packet) == 21  # Official 21-byte scrcpy scroll packet
    assert packet[0] == 3  # TYPE_INJECT_SCROLL_EVENT


def test_inspector_does_not_repeat_input_after_control_socket_error(tmp_path):
    worker = InteractiveStreamWorker("adb", "phone", tmp_path, MagicMock(), MagicMock())
    socket = MagicMock()
    socket.sendall.side_effect = OSError("closed")
    worker._s_ctrl = socket

    with patch("desktop.device_inspector.subprocess.Popen") as adb:
        worker.send_key(4)
        worker.send_text("test")
        adb.assert_not_called()
        assert socket.sendall.call_count == 2
        worker.request_stop()
        worker.send_key(4)
        worker.send_text("test")
        assert socket.sendall.call_count == 2


def test_inspector_adb_commands_use_confirmed_transport_and_server(tmp_path):
    worker = InteractiveStreamWorker(
        "adb", "phone", tmp_path, MagicMock(), MagicMock(), transport="7", adb_server_instance="original",
    )
    with patch("desktop.inspector_stream.local_adb_server_instance", return_value="original"):
        assert worker._adb_command("forward", "tcp:0", "localabstract:scrcpy") == [
            "adb", "-t", "7", "forward", "tcp:0", "localabstract:scrcpy",
        ]
    worker._local_port = 10123
    worker._remote_jar = "/data/local/tmp/test-scrcpy.jar"
    with (
        patch("desktop.inspector_stream.local_adb_server_instance", return_value="replacement"),
        patch("desktop.device_inspector.subprocess.run") as run,
        patch("desktop.device_inspector.subprocess.Popen") as start,
    ):
        worker.open_url("https://example.test")
        worker.stop()
        start.assert_not_called()
        run.assert_not_called()


def test_inspector_broadcast_to_all_slots():
    mock_root = MagicMock()
    mock_adb = MagicMock()
    mock_scrcpy = MagicMock()

    with patch("tkinter.ttk.Frame.__init__", return_value=None), \
         patch("tkinter.BooleanVar"), \
         patch("desktop.device_inspector.DeviceInspectorPanel._create_widgets"):
        panel = DeviceInspectorPanel(mock_root, adb_client=mock_adb, scrcpy_manager=mock_scrcpy)
        slot1 = MagicMock()
        slot2 = MagicMock()
        panel.slots = {"s1": slot1, "s2": slot2}
        panel.active_serial = "s1"

        # Broadcast disabled -> only active slot gets input
        panel.var_broadcast_all = MagicMock()
        panel.var_broadcast_all.get.return_value = False
        panel._send_key(4)
        slot1.send_key.assert_called_with(4)
        slot2.send_key.assert_not_called()

        slot1.reset_mock()
        slot2.reset_mock()

        # Broadcast enabled -> all slots get input
        panel.var_broadcast_all.get.return_value = True
        panel._send_key(3)
        slot1.send_key.assert_called_with(3)
        slot2.send_key.assert_called_with(3)


@pytest.fixture
def inspector(monkeypatch, tmp_path):
    try:
        root = tk.Tk()
    except tk.TclError:
        pytest.skip("Графический дисплей недоступен")
    root.withdraw()
    server = tmp_path / "scrcpy-server"
    server.touch()

    class FakeStream:
        def __init__(self, *, on_frame, on_status, **kwargs):
            self.on_frame = on_frame
            self.running = False
            self.clipboard_updates = SimpleQueue()
            self.paste_text = MagicMock(return_value=True)
            self.copy_text = MagicMock(return_value=True)

        def start(self):
            self.running = True

        def stop(self):
            self.running = False

        request_stop = stop

    monkeypatch.setattr("desktop.device_screen_slot.find_preview_server", lambda **kwargs: server)
    monkeypatch.setattr("desktop.device_screen_slot.InteractiveStreamWorker", FakeStream)
    dialog = MagicMock()
    error = MagicMock()
    monkeypatch.setattr("desktop.device_inspector.filedialog.asksaveasfilename", dialog)
    monkeypatch.setattr("desktop.device_inspector.messagebox.showerror", error)

    panel = DeviceInspectorPanel(root, adb_client=MagicMock(adb_path="adb"))
    panel.set_devices(["phone-a", "phone-b"])
    try:
        yield panel, dialog, error
    finally:
        panel.stop()
        root.destroy()


def poll_slot(slot):
    slot.after_cancel(slot._stream_poll)
    slot._poll_stream()


def test_clipboard_packets_and_fragmented_utf8_reply(tmp_path):
    worker = InteractiveStreamWorker("adb", "phone", tmp_path, MagicMock(), MagicMock())
    client, server = socket.socketpair()
    with client, server:
        client.settimeout(2)
        server.settimeout(2)
        worker._s_ctrl = client
        payload = "Привет 👋".encode()
        assert worker.paste_text(payload.decode())
        assert worker.copy_text()
        assert worker.copy_text(cut=True)
        assert not worker.paste_text("я" * (1 << 18))
        expected = struct.pack(">BQBI", 9, 0, 1, len(payload)) + payload + b"\x08\x01\x08\x02"
        with server.makefile("rb") as stream:
            assert stream.read(len(expected)) == expected
        reader = threading.Thread(target=worker._receive_clipboard, args=(client,), daemon=True)
        reader.start()
        server.sendall(b"\x00" + struct.pack(">I", len(payload)) + payload[:1])
        server.sendall(payload[1:])
        assert worker.clipboard_updates.get(timeout=2) == payload.decode()
        server.shutdown(socket.SHUT_WR)
        reader.join(timeout=2)
        assert not reader.is_alive()


def test_paste_routes_to_focused_screen_or_selected_form_target(inspector):
    panel, _, _ = inspector
    a, b = panel.slots.values()
    assert not b.paste_text("Нет кадра нового подключения")
    b._worker.paste_text.assert_not_called()
    text = "Привет 👋"
    root = panel.winfo_toplevel()
    panel.pack()
    root.deiconify()
    root.update()
    a._last_pil_frame = b._last_pil_frame = Image.new("RGB", (2, 2))
    with patch.object(b, "clipboard_get", return_value=text):
        b.canvas.event_generate("<<Paste>>")
    b._worker.paste_text.assert_called_once_with(text)
    a._worker.paste_text.assert_not_called()
    b.canvas.event_generate("<<Copy>>")
    b._worker.copy_text.assert_called_once_with()
    a._worker.copy_text.assert_not_called()

    panel.entry_text.insert(0, text)
    panel._on_send_text()
    a._worker.paste_text.assert_called_once_with(text)
    assert panel.entry_text.get() == ""
    a._worker.paste_text.return_value = False
    panel.entry_text.insert(0, text)
    panel._on_send_text()
    assert panel.entry_text.get() == text


def test_aqua_command_v_pastes_into_entry(inspector):
    panel, _, _ = inspector
    if panel.tk.call("tk", "windowingsystem") != "aqua":
        pytest.skip("macOS shortcut")
    root = panel.winfo_toplevel()
    panel.pack()
    root.deiconify()
    root.update()
    panel.entry_text.focus_force()
    panel.entry_text.insert(0, "заменить")
    panel.entry_text.selection_range(0, tk.END)
    panel.tk.call("rename", "::tk::GetSelection", "::tk::DroidHubTestGetSelection")
    panel.tk.call("proc", "::tk::GetSelection", "args", "return {Проверка 👋}")
    try:
        panel.entry_text.event_generate("<Command-v>")
        assert panel.entry_text.get() == "Проверка 👋"
    finally:
        panel.tk.call("rename", "::tk::GetSelection", "")
        panel.tk.call("rename", "::tk::DroidHubTestGetSelection", "::tk::GetSelection")


@pytest.mark.parametrize(("keysym", "keycode", "action"), [
    ("Cyrillic_em", (9 << 24) | ord("м"), "Paste"),
    ("Cyrillic_es", (8 << 24) | ord("с"), "Copy"),
])
def test_aqua_command_uses_physical_key_with_russian_layout(keysym, keycode, action):
    widget = MagicMock()
    widget.tk.call.return_value = "aqua"
    bind_edit_shortcuts(widget)
    handlers = dict(call.args for call in widget.bind.call_args_list)
    event = SimpleNamespace(keysym=keysym, keycode=keycode)
    assert handlers["<Command-KeyPress>"](event) == "break"
    widget.event_generate.assert_called_once_with(f"<<{action}>>")


def test_precise_trackpad_scroll_combines_axes_and_respects_letterboxing(inspector):
    panel, _, _ = inspector
    a, b = panel.slots.values()
    a._render_metrics = (10, 20, 100, 200, 500, 1000)
    a._worker.send_scroll = MagicMock()
    delta = int.from_bytes(struct.pack(">hh", -10, 20), "big", signed=True)
    a._on_touchpad_scroll(SimpleNamespace(x=30, y=60, delta=delta))
    a._worker.send_scroll.assert_called_once_with(100, 200, 500, 1000, hscroll=0.25, vscroll=0.25)
    a._on_touchpad_scroll(SimpleNamespace(x=5, y=60, delta=delta))
    assert a._worker.send_scroll.call_count == 1


def test_external_mode_owns_only_windows_opened_by_inspector(inspector):
    panel, _, _ = inspector
    manager = MagicMock()
    manager.start.side_effect = [(True, None), (False, "Уже запущено"), (True, None), (False, "Уже запущено")]
    sessions = {"phone-a": object(), "phone-b": object()}
    manager.get_session.side_effect = sessions.get
    panel.scrcpy_manager = manager

    panel._toggle_mode()
    assert not panel.embedded_mode
    assert set(panel._external_sessions) == {"phone-a"}
    panel._restart_stream()
    sessions["phone-a"] = object()
    panel.stop()
    manager.stop.assert_called_once_with("phone-a")
    assert panel.current_serial is None
    assert panel._device_targets == []


def test_usb_reconnect_restores_only_owned_external_window(inspector):
    panel, _, _ = inspector
    manager = MagicMock()
    neighbor = object()
    sessions = {"phone-a": neighbor}

    def start(serial, **_kwargs):
        if serial in sessions:
            return False, "Уже запущено"
        sessions[serial] = object()
        return True, None

    manager.start.side_effect = start
    manager.get_session.side_effect = sessions.get
    manager.stop.side_effect = sessions.pop
    panel.scrcpy_manager = manager
    panel._toggle_mode()
    first_session = sessions["phone-b"]
    manager.start.reset_mock()

    panel.sync_usb_connections({"phone-a": ("ready", "1", None), "phone-b": ("disconnected", None, None)})
    manager.stop.assert_called_once_with("phone-b")
    assert "Ожидание USB" in panel.lbl_status.cget("text")
    panel.sync_usb_connections({"phone-a": ("ready", "1", None), "phone-b": ("ready", "3", None)})
    manager.start.assert_called_once_with("phone-b", title="phone-b", extra_args=["--stay-awake"])
    assert sessions["phone-a"] is neighbor
    assert sessions["phone-b"] is not first_session


def frame(color):
    return Image.new("RGB", (27, 43), color)


def test_usb_wait_clears_old_frame_and_restores_same_slot(inspector):
    panel, _, _ = inspector
    a, b = panel.slots.values()
    old_worker, neighbor = a._worker, b._worker
    old_worker.on_frame(frame("red"))
    poll_slot(a)
    assert panel.btn_save_frame.instate(["!disabled"])

    panel.sync_usb_connections({"phone-a": ("unauthorized", "1", None), "phone-b": ("ready", "2", None)})
    assert not old_worker.running
    assert a.current_frame() is None
    assert panel.btn_save_frame.instate(["disabled"])
    assert "Подтвердите USB-отладку" in a.placeholder_label.cget("text")
    old_worker.on_frame(frame("blue"))

    panel.sync_usb_connections({"phone-a": ("ready", "3", None), "phone-b": ("ready", "2", None)})
    assert panel.slots["phone-a"] is a
    assert panel.active_serial == "phone-a"
    assert b._worker is neighbor
    assert a._worker is not old_worker
    assert a.current_frame() is None
    new_frame = frame("green")
    a._worker.on_frame(new_frame)
    poll_slot(a)
    assert a.current_frame() is new_frame
    assert panel.btn_save_frame.instate(["!disabled"])


def test_save_frame_uses_active_phone_and_freezes_png_before_dialog(inspector, tmp_path):
    panel, dialog, error = inspector
    a, b = panel.slots.values()
    panel.var_broadcast_all.set(True)
    assert panel.btn_save_frame.instate(["disabled"])
    b._worker.on_frame(frame("blue"))
    poll_slot(b)
    assert panel.btn_save_frame.instate(["disabled"])

    a._worker.on_frame(frame("red"))
    poll_slot(a)
    assert panel.btn_save_frame.instate(["!disabled"])
    panel.set_active_device("phone-b")
    selected = frame("green")
    b._worker.on_frame(selected)
    path = tmp_path / "screen.png"

    def choose_path(**kwargs):
        assert kwargs["defaultextension"] == ".png"
        panel.set_active_device("phone-a")
        b._worker.on_frame(frame("black"))
        return str(path)

    dialog.side_effect = choose_path
    panel.btn_save_frame.invoke()
    with Image.open(path) as saved:
        assert saved.format == "PNG"
        assert saved.size == selected.size
        assert saved.tobytes() == selected.tobytes()
    assert list(tmp_path.glob("*.png")) == [path]
    panel.adb_client.assert_not_called()
    assert panel.adb_client.method_calls == []
    error.assert_not_called()


def test_save_frame_disabled_after_switch_loss_restart_and_stop(inspector):
    panel, dialog, _ = inspector
    a, b = panel.slots.values()
    a._worker.on_frame(frame("red"))
    poll_slot(a)
    assert panel.btn_save_frame.instate(["!disabled"])
    panel.set_active_device("phone-b")
    assert panel.btn_save_frame.instate(["disabled"])

    b._worker.on_frame(frame("blue"))
    poll_slot(b)
    assert panel.btn_save_frame.instate(["!disabled"])
    b._worker.running = False
    panel._save_frame()  # Клик до следующего опроса потока.
    assert panel.btn_save_frame.instate(["disabled"])
    poll_slot(b)
    dialog.assert_not_called()

    old_worker = a._worker
    panel._restart_stream()
    a = panel.slots["phone-a"]
    old_worker.on_frame(frame("red"))
    poll_slot(a)
    assert panel.btn_save_frame.instate(["disabled"])
    a._worker.on_frame(frame("green"))
    poll_slot(a)
    assert panel.btn_save_frame.instate(["!disabled"])
    panel.stop()
    assert panel.btn_save_frame.instate(["disabled"])


def test_cancel_frame_save_does_not_create_file(inspector, tmp_path):
    panel, dialog, error = inspector
    a = panel.slots["phone-a"]
    a._worker.on_frame(frame("red"))
    poll_slot(a)
    before = set(tmp_path.iterdir())
    dialog.return_value = ""
    panel.btn_save_frame.invoke()
    dialog.assert_called_once()
    assert set(tmp_path.iterdir()) == before
    error.assert_not_called()


def test_frame_write_error_reports_reason_and_preserves_destination(inspector, tmp_path, monkeypatch):
    panel, dialog, error = inspector
    a = panel.slots["phone-a"]
    a._worker.on_frame(frame("red"))
    poll_slot(a)
    path = tmp_path / "screen.png"
    path.write_bytes(b"original")
    before = set(tmp_path.iterdir())
    dialog.return_value = str(path)

    def fail_write(self, output, *, format):
        output.write(b"partial")
        raise OSError("No space left on device")

    monkeypatch.setattr(Image.Image, "save", fail_write)
    panel.btn_save_frame.invoke()
    error.assert_called_once_with("Не удалось сохранить кадр", "No space left on device", parent=panel)
    assert path.read_bytes() == b"original"
    assert set(tmp_path.iterdir()) == before
