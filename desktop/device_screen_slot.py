"""Виджет экрана отдельного телефона и обработка событий ввода."""

from __future__ import annotations

import struct
import tkinter as tk
from dataclasses import dataclass
from pathlib import Path
from queue import Empty
from typing import Any, Callable

from PIL import Image, ImageTk

from desktop import theme
from desktop.edit_shortcuts import bind_edit_shortcuts
from desktop.inspector_stream import InteractiveStreamWorker
from desktop.scrcpy_video import find_preview_server
from desktop.theme import (
    ACCENT,
    BACKGROUND,
    BORDER,
    BORDER_SUBTLE,
    MUTED,
    RECESS,
    SURFACE,
    SURFACE_HOVER,
    TEXT,
)

_USB_WAIT_LABELS = {
    "disconnected": "USB отключён. Подключите телефон.",
    "unauthorized": "Подтвердите USB-отладку на телефоне.",
    "offline": "USB подключён, телефон пока не отвечает.",
    "ambiguous": "ADB видит несколько подключений с этим номером.",
    "unverified": "ADB пока не подтвердил USB-подключение.",
}

_ANDROID_EDIT_KEYS = {
    "BackSpace": 67, "Delete": 112, "Return": 66, "KP_Enter": 66,
    "Tab": 61, "Escape": 4, "Left": 21, "Right": 22, "Up": 19,
    "Down": 20, "Home": 122, "End": 123, "Prior": 92, "Next": 93,
}


InspectorUSBConnection = tuple[str, str | None, str | None]


@dataclass
class _StreamDisplay:
    """Последний кадр и статус одного экземпляра потока."""

    frame: Image.Image | None = None
    status: str = "Запуск..."


class DeviceScreenSlot(tk.Frame):
    """Один слот экрана устройства внутри мультиэкранной панели."""

    def __init__(
        self,
        parent: tk.Misc,
        serial: str,
        name: str | None,
        adb_path: str,
        scrcpy_path: str,
        on_focus: Callable[[str], None],
        on_close: Callable[[str], None] | None = None,
        *,
        on_frame_availability: Callable[[], None],
        on_escape: Callable[[], None] | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(
            parent,
            bg=RECESS,
            highlightbackground=BORDER_SUBTLE,
            highlightthickness=2,
            **kwargs,
        )
        self.serial = serial
        self.name = name or serial
        self.adb_path = adb_path
        self.scrcpy_path = scrcpy_path
        self.on_focus = on_focus
        self.on_close_slot = on_close
        self.on_frame_availability = on_frame_availability
        self.on_escape = on_escape

        self._worker: InteractiveStreamWorker | None = None
        self.usb_connection: InspectorUSBConnection = ("ready", None, None)
        self._stream_display = _StreamDisplay()
        self._stream_poll: str | None = None
        self._displayed_status = ""
        self._last_pil_frame: Image.Image | None = None
        self._current_photo: ImageTk.PhotoImage | None = None
        self._render_metrics: tuple[int, int, int, int, int, int] | None = None
        self._is_touching: bool = False
        self._canvas_img_id: int | None = None
        self.is_active: bool = False

        self._create_widgets()

    def _create_widgets(self) -> None:
        # Верхняя панель слота с именем, статусом и кнопкой закрытия
        top_bar = tk.Frame(self, bg=SURFACE, height=32)
        top_bar.pack(fill=tk.X, side=tk.TOP)
        top_bar.pack_propagate(False)
        tk.Frame(self, height=1, bg=BORDER_SUBTLE).pack(fill=tk.X, side=tk.TOP)

        display_title = self.name if self.name == self.serial else f"{self.name} ({self.serial[-4:]})"
        self.lbl_title = tk.Label(
            top_bar,
            text=display_title,
            font=theme.BOLD_FONT,
            bg=SURFACE,
            fg=TEXT,
            anchor=tk.W,
        )
        self.lbl_title.pack(side=tk.LEFT, padx=8)

        if self.on_close_slot:
            btn_close = tk.Label(
                top_bar,
                text="✕",
                font=theme.SMALL_FONT,
                bg=SURFACE,
                fg=MUTED,
                padx=7,
                pady=2,
                cursor="hand2",
            )
            btn_close.pack(side=tk.RIGHT, padx=(2, 4))
            btn_close.bind("<Button-1>", lambda _e: self.on_close_slot(self.serial) if self.on_close_slot else None)
            btn_close.bind("<Enter>", lambda _e: btn_close.config(bg=SURFACE_HOVER, fg=TEXT))
            btn_close.bind("<Leave>", lambda _e: btn_close.config(bg=SURFACE, fg=MUTED))

        self.lbl_status = tk.Label(
            top_bar,
            text="Запуск...",
            font=theme.SMALL_FONT,
            bg=SURFACE,
            fg=MUTED,
        )
        self.lbl_status.pack(side=tk.RIGHT, padx=6)

        # Холст для видеопотока
        self.canvas = tk.Canvas(
            self,
            bg=RECESS,
            highlightthickness=0,
            cursor="hand2",
            takefocus=True,
        )
        self.canvas.pack(fill=tk.BOTH, expand=True)

        self.placeholder_label = tk.Label(
            self.canvas,
            text="⚡ Подключение scrcpy 60 FPS...",
            justify=tk.CENTER,
            bg=BACKGROUND,
            fg=MUTED,
            font=("Helvetica", 11),
        )
        self.placeholder_win_id: int | None = self.canvas.create_window(
            150, 250, window=self.placeholder_label, anchor=tk.CENTER
        )

        # Привязка событий окна, мыши и жестов тачпада
        self.canvas.bind("<Configure>", self._on_canvas_configure)
        self.canvas.bind("<FocusIn>", lambda _event: self.on_focus(self.serial))
        self.canvas.bind("<Button-1>", self._on_mouse_down)
        self.canvas.bind("<B1-Motion>", self._on_mouse_drag)
        self.canvas.bind("<ButtonRelease-1>", self._on_mouse_up)
        self.canvas.bind("<Button-2>", self._on_right_click)
        self.canvas.bind("<Button-3>", self._on_right_click)
        self.canvas.bind("<MouseWheel>", self._on_mouse_wheel)
        self.canvas.bind("<Shift-MouseWheel>", self._on_mouse_wheel_horizontal)
        window_system = self.tk.call("tk", "windowingsystem")
        self._shortcut_mask = 0x0C if window_system == "aqua" else 0x04
        if window_system == "x11":
            self.canvas.bind("<Button-4>", self._on_mouse_wheel)
            self.canvas.bind("<Button-5>", self._on_mouse_wheel)
        if window_system == "aqua":
            try:
                self.canvas.bind("<TouchpadScroll>", self._on_touchpad_scroll)
            except tk.TclError:
                pass  # Older Aqua Tk delivers scrolling as MouseWheel.
        for action in ("Copy", "Cut", "Paste"):
            self.canvas.bind(f"<<{action}>>", getattr(self, f"_on_{action.lower()}"))
        self.canvas.bind("<<SelectAll>>", self._on_select_all)
        bind_edit_shortcuts(self.canvas)
        self.canvas.bind("<Key>", self._on_key_press)

    def set_active(self, active: bool) -> None:
        self.is_active = active
        try:
            if active:
                self.config(highlightbackground=ACCENT, highlightthickness=2)
                if hasattr(self, "lbl_title"):
                    self.lbl_title.config(fg=ACCENT)
            else:
                self.config(highlightbackground=BORDER_SUBTLE, highlightthickness=2)
                if hasattr(self, "lbl_title"):
                    self.lbl_title.config(fg=TEXT)
        except Exception:
            pass

    def start_stream(self) -> None:
        self.stop_stream(wait=False)
        self._show_placeholder("Подключение scrcpy…")
        server_path = find_preview_server(scrcpy_path=self.scrcpy_path)
        if not server_path:
            for cand in [
                Path("/tmp/scrcpy-tools/scrcpy-server"),
                Path("/opt/homebrew/share/scrcpy/scrcpy-server"),
                Path("/usr/local/share/scrcpy/scrcpy-server"),
            ]:
                if cand.is_file():
                    server_path = cand
                    break

        if not server_path or not server_path.is_file():
            self.lbl_status.config(text="scrcpy-server не найден")
            return

        display = self._stream_display
        _, transport, instance = self.usb_connection
        self._worker = InteractiveStreamWorker(
            adb_path=self.adb_path,
            serial=self.serial,
            server_path=server_path,
            on_frame=lambda frame: setattr(display, "frame", frame),
            on_status=lambda status: setattr(display, "status", status),
            transport=transport,
            adb_server_instance=instance,
        )
        self._worker.start()
        self._poll_stream()

    def current_frame(self) -> Image.Image | None:
        frame = self._stream_display.frame
        if self._worker is not None and self._worker.running:
            return frame
        return None

    def _poll_stream(self) -> None:
        self._stream_poll = None
        frame = self.current_frame()
        if frame is not self._last_pil_frame:
            availability_changed = (frame is None) != (self._last_pil_frame is None)
            self._last_pil_frame = frame
            if availability_changed:
                self.on_frame_availability()
            self._render_current_frame()
        status = self._stream_display.status
        if status != self._displayed_status:
            self.lbl_status.config(text=status)
            self._displayed_status = status
        if self._worker is not None and self._worker.running:
            self._apply_clipboard_updates()
            self._stream_poll = self.after(16, self._poll_stream)
        else:
            # Поток мог завершиться во время отрисовки последнего кадра.
            self._stream_display.frame = None
            self._last_pil_frame = None
            self.on_frame_availability()

    def _show_placeholder(self, message: str) -> None:
        self.placeholder_label.config(text=message)
        if self.placeholder_win_id is None:
            self.placeholder_win_id = self.canvas.create_window(
                self.canvas.winfo_width() // 2, self.canvas.winfo_height() // 2,
                window=self.placeholder_label, anchor=tk.CENTER,
            )

    def _on_canvas_configure(self, event: tk.Event) -> None:
        if self.placeholder_win_id is not None:
            self.canvas.coords(self.placeholder_win_id, event.width // 2, event.height // 2)
        self._render_current_frame()

    def _render_current_frame(self) -> None:
        if self._last_pil_frame is None:
            return

        try:
            cw = max(10, int(self.canvas.winfo_width()))
            ch = max(10, int(self.canvas.winfo_height()))
        except (TypeError, ValueError):
            cw, ch = 300, 600

        fw, fh = self._last_pil_frame.size
        if fw <= 0 or fh <= 0 or cw <= 1 or ch <= 1:
            return

        if self.placeholder_win_id is not None:
            self.canvas.delete(self.placeholder_win_id)
            self.placeholder_win_id = None

        # Пропорциональное масштабирование (letterboxing)
        ar = fw / fh
        if cw / ch > ar:
            render_h = max(10, ch)
            render_w = max(10, int(render_h * ar))
        else:
            render_w = max(10, cw)
            render_h = max(10, int(render_w / ar))

        offset_x = (cw - render_w) // 2
        offset_y = (ch - render_h) // 2

        scaled = self._last_pil_frame.resize((render_w, render_h), Image.Resampling.BILINEAR)
        self._current_photo = ImageTk.PhotoImage(scaled)

        cx = offset_x + render_w // 2
        cy = offset_y + render_h // 2

        if self._canvas_img_id is None:
            self._canvas_img_id = self.canvas.create_image(cx, cy, image=self._current_photo, anchor=tk.CENTER)
        else:
            self.canvas.itemconfig(self._canvas_img_id, image=self._current_photo)
            self.canvas.coords(self._canvas_img_id, cx, cy)

        self._render_metrics = (offset_x, offset_y, render_w, render_h, fw, fh)

    # --- Сенсорный ввод мыши и тачпада MacBook ---

    def _map_coords(self, cx: int, cy: int) -> tuple[int, int, int, int] | None:
        if not self._render_metrics:
            return None
        offset_x, offset_y, rw, rh, fw, fh = self._render_metrics
        if rw <= 0 or rh <= 0:
            return None
        if cx < offset_x or cx >= offset_x + rw or cy < offset_y or cy >= offset_y + rh:
            return None
        dx = int((cx - offset_x) / rw * fw)
        dy = int((cy - offset_y) / rh * fh)
        return max(0, min(fw - 1, dx)), max(0, min(fh - 1, dy)), fw, fh

    def _on_mouse_down(self, event: tk.Event) -> None:
        self.canvas.focus_set()
        self.on_focus(self.serial)
        res = self._map_coords(event.x, event.y)
        if res and self._worker:
            dx, dy, fw, fh = res
            self._is_touching = True
            self._worker.send_touch(0, dx, dy, fw, fh)

    def _on_mouse_drag(self, event: tk.Event) -> None:
        if self._is_touching and self._worker and self._render_metrics:
            offset_x, offset_y, rw, rh, fw, fh = self._render_metrics
            rel_x = max(0, min(rw - 1, event.x - offset_x))
            rel_y = max(0, min(rh - 1, event.y - offset_y))
            dx = int(rel_x / rw * fw)
            dy = int(rel_y / rh * fh)
            self._worker.send_touch(2, dx, dy, fw, fh)

    def _on_mouse_up(self, event: tk.Event) -> None:
        if self._is_touching and self._worker and self._render_metrics:
            self._is_touching = False
            offset_x, offset_y, rw, rh, fw, fh = self._render_metrics
            rel_x = max(0, min(rw - 1, event.x - offset_x))
            rel_y = max(0, min(rh - 1, event.y - offset_y))
            dx = int(rel_x / rw * fw)
            dy = int(rel_y / rh * fh)
            self._worker.send_touch(1, dx, dy, fw, fh)

    def _on_right_click(self, event: tk.Event) -> None:
        """Правый клик = Назад на устройстве."""
        self.send_key(4)

    def _on_mouse_wheel(self, event: tk.Event) -> None:
        delta = {4: 120, 5: -120}.get(event.num, event.delta)
        self._send_scroll(event, 0, delta / 150)

    def _on_mouse_wheel_horizontal(self, event: tk.Event) -> None:
        self._send_scroll(event, event.delta / 150, 0)

    def _on_touchpad_scroll(self, event: tk.Event) -> None:
        # Aqua Tk packs two signed, 16-bit precise deltas into %D.
        dx, dy = struct.unpack(">hh", (event.delta & 0xFFFFFFFF).to_bytes(4, "big"))
        self._send_scroll(event, -dx / 40, dy / 80)

    def _send_scroll(self, event: tk.Event, hscroll: float, vscroll: float) -> None:
        position = self._map_coords(event.x, event.y)
        if self._worker and position and (hscroll or vscroll):
            self._worker.send_scroll(*position, hscroll=hscroll, vscroll=vscroll)

    def _on_paste(self, _event: tk.Event) -> str:
        try:
            text = self.clipboard_get()
        except tk.TclError:
            return "break"
        if text and not self.paste_text(text):
            self.bell()
        return "break"

    def _on_copy(self, _event: tk.Event) -> str:
        if self._worker and self._has_live_frame():
            self._worker.copy_text()
        return "break"

    def _on_cut(self, _event: tk.Event) -> str:
        if self._worker and self._has_live_frame():
            self._worker.copy_text(cut=True)
        return "break"

    def _on_select_all(self, _event: tk.Event) -> str:
        if self._worker and self._has_live_frame():
            self._worker.send_key(29, 0x1000)  # Android Ctrl+A
        return "break"

    def _apply_clipboard_updates(self) -> None:
        updates = self._worker.clipboard_updates
        try:
            while True:
                text = updates.get_nowait()
                if self.canvas.focus_get() is self.canvas:
                    self.clipboard_clear()
                    self.clipboard_append(text)
        except Empty:
            pass

    def _on_key_press(self, event: tk.Event) -> str | None:
        if event.keysym == "Escape" and self.on_escape is not None:
            self.on_escape()
            return "break"
        if not self._worker or not self._has_live_frame():
            return
        keysym = event.keysym
        if keysym in ("Tab", "ISO_Left_Tab") and event.state & self._shortcut_mask:
            return None
        if keysym in _ANDROID_EDIT_KEYS:
            self._worker.send_key(_ANDROID_EDIT_KEYS[keysym], event.state & 1)
            return "break"
        elif keysym.lower() == "a" and event.state & self._shortcut_mask:
            return self._on_select_all(event)
        elif not event.state & self._shortcut_mask and event.char and event.char.isprintable():
            self.send_text(event.char)
            return "break"

    def _has_live_frame(self) -> bool:
        return self._last_pil_frame is not None

    def send_key(self, keycode: int) -> None:
        if self._worker and self._has_live_frame():
            self._worker.send_key(keycode)

    def send_text(self, text: str) -> None:
        if self._worker and self._has_live_frame():
            self._worker.send_text(text)

    def paste_text(self, text: str) -> bool:
        return self._worker is not None and self._has_live_frame() and self._worker.paste_text(text)

    def open_url(self, url: str) -> None:
        if self._worker and self._has_live_frame():
            self._worker.open_url(url)

    def wait_for_usb(self, state: str) -> None:
        self.stop_stream(wait=False)
        self.lbl_status.config(text="Ожидание USB")
        self._show_placeholder(_USB_WAIT_LABELS.get(state, _USB_WAIT_LABELS["unverified"]))

    def stop_stream(self, *, wait: bool = True) -> None:
        worker, self._worker = self._worker, None
        self._stream_display = _StreamDisplay()
        if self._stream_poll is not None:
            self.after_cancel(self._stream_poll)
            self._stream_poll = None

        self._last_pil_frame = None
        self._render_metrics = None
        self._is_touching = False
        self._displayed_status = ""
        self.on_frame_availability()
        if worker is not None:
            if wait:
                worker.stop()
            else:
                worker.request_stop()
        self._current_photo = None
        if self._canvas_img_id is not None:
            self.canvas.delete(self._canvas_img_id)
            self._canvas_img_id = None
        self.lbl_status.config(text="Отключено")
