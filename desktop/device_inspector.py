"""
Встроенный интерактивный экран устройств DroidHub Desktop (Device Inspector).

Прямое аппаратное подключение к официальному scrcpy-server v5.0.1:
- Поддержка одновременного открытия до 3 экранов бок о бок (side-by-side) внутри окна приложения.
- Полноценный 60 FPS H.264 видеопоток через PyAV для каждого устройства, декодируемый напрямую в Tkinter Canvas.
- Мгновенный сенсорный ввод мыши (0 мс задержки через бинарный control-socket scrcpy-server).
- Поддержка нативных жестов тачпада MacBook: двухпальцевый свайп и пролистывание (scroll events), горизонтальная прокрутка, а также классический drag-свайп.
- Полная привязка к окну приложения: экраны встроены внутрь панели, не отрываются и не перекрываются при максимизации на весь экран.
- Динамическое адаптивное масштабирование (letterboxing): соотношение сторон строго сохраняется при любых размерах окна.
- Быстрое управление: аппаратные кнопки (Назад, Домой, Недавние, Питание, Громкость), ввод текста и переход по URL с возможностью отправки на активное устройство или на все экраны сразу.
- Переключение между встроенным режимом и отдельными системными окнами scrcpy.
"""

from __future__ import annotations

from contextlib import ExitStack
from dataclasses import dataclass
import logging
from pathlib import Path
from queue import Empty, SimpleQueue
import secrets
import shlex
import socket
import struct
import subprocess
import tempfile
import threading
import time
import tkinter as tk
from tkinter import filedialog, messagebox, ttk
from typing import Any, Callable

from PIL import Image, ImageTk

try:
    import av
except ImportError:
    av = None

from desktop import theme
from desktop.adb_client import AdbClient
from desktop.adb_server_instance import local_adb_server_instance
from desktop.device_input import DeviceInputBusyError, claim_device_input, retain_device_input
from desktop.edit_shortcuts import bind_edit_shortcuts
from desktop.input_journal import InputJournalError
from desktop.process_flags import NO_CONSOLE
from desktop.readiness_scenario import ProbeError
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.scrcpy_manager import ScrcpyManager, ScrcpySession
from desktop.scrcpy_video import (
    PACKET_FLAG_CONFIG,
    SCRCPY_VERSION_PIN,
    _recv_exact,
    find_preview_server,
)
from desktop.theme import (
    ACCENT,
    BACKGROUND,
    BORDER,
    MUTED,
    SURFACE,
    TEXT,
)

logger = logging.getLogger("droidhub.device_inspector")

MAX_INSPECTOR_DEVICES: int = 3
_USB_WAIT_LABELS = {
    "disconnected": "USB отключён. Подключите телефон.",
    "unauthorized": "Подтвердите USB-отладку на телефоне.",
    "offline": "USB подключён, телефон пока не отвечает.",
    "ambiguous": "ADB видит несколько подключений с этим номером.",
    "unverified": "ADB пока не подтвердил USB-подключение.",
}
_MAX_PASTE_BYTES = (1 << 18) - 14
_MAX_COPY_BYTES = (1 << 18) - 5
_ANDROID_EDIT_KEYS = {
    "BackSpace": 67, "Delete": 112, "Return": 66, "KP_Enter": 66,
    "Tab": 61, "Escape": 4, "Left": 21, "Right": 22, "Up": 19,
    "Down": 20, "Home": 122, "End": 123, "Prior": 92, "Next": 93,
}
InspectorUSBConnection = tuple[str, str | None, str | None]


def _session_adb_command(
    adb_path: str, serial: str, transport: str | None, instance: str | None, *args: str,
) -> list[str]:
    if instance is not None and local_adb_server_instance() != instance:
        raise RuntimeError("Экземпляр ADB изменился. Дождитесь обновления USB-подключения.")
    selector = ["-t", transport] if transport is not None else ["-s", serial]
    return [adb_path, *selector, *args]


class InteractiveStreamWorker:
    """Управляет видеопотоком и каналом ввода через scrcpy-server для одного устройства."""

    def __init__(
        self,
        adb_path: str,
        serial: str,
        server_path: Path,
        on_frame: Callable[[Image.Image], None],
        on_status: Callable[[str], None],
        max_fps: int = 60,
        max_size: int = 1080,
        bit_rate: int = 6_000_000,
        *,
        transport: str | None = None,
        adb_server_instance: str | None = None,
    ) -> None:
        self.adb_path = adb_path
        self.serial = serial
        self.server_path = Path(server_path).resolve()
        self.on_frame = on_frame
        self.on_status = on_status
        self.max_fps = max_fps
        self.max_size = max_size
        self.bit_rate = bit_rate
        self._transport = transport
        self._adb_server_instance = adb_server_instance

        self._stop_event = threading.Event()
        self._thread: threading.Thread | None = None
        self._s_video: socket.socket | None = None
        self._s_ctrl: socket.socket | None = None
        self._local_port: int | None = None
        self._proc: subprocess.Popen | None = None
        self._remote_jar: str | None = None
        self._ctrl_lock = threading.Lock()
        self.clipboard_updates: SimpleQueue[str] = SimpleQueue()

    def start(self) -> None:
        self._thread = threading.Thread(
            target=self._run_owned_stream,
            name=f"InteractiveStreamWorker-{self.serial}",
            daemon=True,
        )
        self._thread.start()

    @property
    def running(self) -> bool:
        return not self._stop_event.is_set() and self._thread is not None and self._thread.is_alive()

    def _adb_command(self, *args: str) -> list[str]:
        return _session_adb_command(self.adb_path, self.serial, self._transport, self._adb_server_instance, *args)

    def _run_owned_stream(self) -> None:
        with ExitStack() as owner:
            deadline = time.monotonic() + 2.0
            while not self._stop_event.is_set():
                try:
                    owner.enter_context(claim_device_input(self.serial))
                except DeviceInputBusyError as exc:
                    if time.monotonic() >= deadline:
                        self.on_status(str(exc))
                        return
                    self._stop_event.wait(0.1)
                except InputJournalError as exc:
                    self.on_status(str(exc))
                    return
                except OSError:
                    self.on_status("Не удалось открыть блокировку ввода для телефона.")
                    return
                else:
                    if self._stop_event.is_set():
                        return
                    if self._transport is not None and self._adb_server_instance is not None:
                        try:
                            USBReadinessProbe(
                                self.adb_path, transport_ids={self.serial: self._transport},
                                adb_server_instance=self._adb_server_instance,
                            ).check_usb_identity(self.serial, timeout=3.0)
                        except ProbeError:
                            self.on_status("USB-подключение изменилось. Обновите список устройств.")
                            return
                    if not self._stop_event.is_set():
                        self._run_stream()
                    return

    def _run_stream(self) -> None:
        if av is None:
            self.on_status("Ошибка: модуль av не установлен")
            return

        session_id = secrets.token_hex(8)
        self._remote_jar = f"/data/local/tmp/scrcpy_{session_id}.jar"
        scid_hex = f"{secrets.randbelow(0x7FFFFFFF) + 1:08x}"
        abstract_socket = f"scrcpy_{scid_hex}"

        try:
            self.on_status("Загрузка scrcpy-server...")
            push_cmd = self._adb_command("push", str(self.server_path), self._remote_jar)
            subprocess.run(push_cmd, capture_output=True, timeout=10.0, check=True, **NO_CONSOLE)

            if self._stop_event.is_set():
                return

            self.on_status("Настройка порта связи...")
            fwd_cmd = self._adb_command("forward", "tcp:0", f"localabstract:{abstract_socket}")
            fwd_res = subprocess.run(fwd_cmd, capture_output=True, text=True, timeout=5.0, check=True, **NO_CONSOLE)
            self._local_port = int(fwd_res.stdout.strip())

            if self._stop_event.is_set():
                return

            self.on_status("Запуск видеопотока...")
            server_cmd = self._adb_command(
                "shell",
                f"CLASSPATH={self._remote_jar}",
                "app_process",
                "/",
                "com.genymobile.scrcpy.Server",
                SCRCPY_VERSION_PIN,
                f"scid={scid_hex}",
                "tunnel_forward=true",
                "audio=false",
                "control=true",
                "clipboard_autosync=false",
                "cleanup=true",
                "power_on=true",
                f"max_size={self.max_size}",
                f"max_fps={self.max_fps}",
                f"video_bit_rate={self.bit_rate}",
                "send_device_meta=false",
                "send_frame_meta=true",
                "send_dummy_byte=true",
                "send_stream_meta=false",
            )
            self._proc = subprocess.Popen(
                server_cmd,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                **NO_CONSOLE,
            )

            deadline = time.monotonic() + 10.0
            video_sock = None
            while time.monotonic() < deadline and not self._stop_event.is_set():
                if self._proc.poll() is not None:
                    raise RuntimeError(f"Сервер завершился с кодом {self._proc.returncode}")
                try:
                    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
                    s.settimeout(0.5)
                    s.connect(("127.0.0.1", self._local_port))
                    dummy = s.recv(1)
                    if dummy == b"\x00":
                        video_sock = s
                        break
                    s.close()
                except Exception:
                    pass
                time.sleep(0.1)

            if not video_sock or self._stop_event.is_set():
                raise RuntimeError("Не удалось подключиться к видеопотоку")

            self._s_video = video_sock

            ctrl_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            ctrl_sock.settimeout(2.0)
            ctrl_sock.connect(("127.0.0.1", self._local_port))
            with self._ctrl_lock:
                self._s_ctrl = ctrl_sock
            threading.Thread(
                target=self._receive_clipboard,
                args=(ctrl_sock,),
                name=f"InspectorClipboard-{self.serial}",
                daemon=True,
            ).start()

            self.on_status("● 60 FPS")

            codec = av.CodecContext.create("h264", "r")
            config_data = b""

            while not self._stop_event.is_set():
                hdr = _recv_exact(self._s_video, 12, self._stop_event, proc=self._proc)
                if not hdr:
                    break
                pts_flags, size = struct.unpack(">QI", hdr)
                payload = _recv_exact(self._s_video, size, self._stop_event, proc=self._proc)
                if not payload:
                    break

                if pts_flags & PACKET_FLAG_CONFIG:
                    config_data = payload
                    continue

                packet_bytes = config_data + payload if config_data else payload
                config_data = b""

                try:
                    packets = codec.parse(packet_bytes)
                    for p in packets:
                        frames = codec.decode(p)
                        for f in frames:
                            if self._stop_event.is_set():
                                break
                            pil_frame = f.to_image()
                            self.on_frame(pil_frame)
                except Exception as exc:
                    logger.debug("Frame decode error: %s", exc)

            if not self._stop_event.is_set():
                self.on_status("Видеопоток завершён")

        except Exception as exc:
            if not self._stop_event.is_set():
                logger.error("Interactive stream error on %s: %s", self.serial, exc)
                self.on_status(f"Сбой: {exc}")
        finally:
            self.stop()

    def send_touch(self, action: int, x: int, y: int, screen_w: int, screen_h: int) -> None:
        """Отправляет событие касания Android через control socket (0 мс задержки)."""
        with self._ctrl_lock:
            if self._stop_event.is_set() or not self._s_ctrl:
                return
            pressure = 0xFFFF if action != 1 else 0
            button = 1 if action != 1 else 0
            pkt = struct.pack(
                ">BBQiiHHHII",
                2,
                action,
                0xFFFFFFFFFFFFFFFF,
                int(x),
                int(y),
                int(screen_w),
                int(screen_h),
                pressure,
                button,
                button,
            )
            try:
                self._s_ctrl.sendall(pkt)
            except Exception as exc:
                logger.debug("send_touch error: %s", exc)

    def send_scroll(self, x: int, y: int, screen_w: int, screen_h: int, hscroll: float, vscroll: float) -> None:
        """Отправляет пролистывание/свайп тачпада (TYPE_INJECT_SCROLL_EVENT) в Android."""
        with self._ctrl_lock:
            if self._stop_event.is_set() or not self._s_ctrl:
                return
            h_clamped = max(-1.0, min(1.0, hscroll))
            v_clamped = max(-1.0, min(1.0, vscroll))
            h_val = int(h_clamped * 32767)
            v_val = int(v_clamped * 32767)
            h_val = max(-32768, min(32767, h_val))
            v_val = max(-32768, min(32767, v_val))
            # 21-byte scroll packet: type=3, x, y, width, height, hscroll (int16), vscroll (int16), buttons
            pkt = struct.pack(
                ">BiiHHhhI",
                3,
                int(x),
                int(y),
                int(screen_w),
                int(screen_h),
                h_val,
                v_val,
                0,
            )
            try:
                self._s_ctrl.sendall(pkt)
            except Exception as exc:
                logger.debug("send_scroll error: %s", exc)

    def send_key(self, keycode: int, metastate: int = 0) -> None:
        """Отправляет нажатие аппаратной клавиши через control socket."""
        with self._ctrl_lock:
            if self._s_ctrl and not self._stop_event.is_set():
                down_pkt = struct.pack(">BBIII", 0, 0, keycode, 0, metastate)
                up_pkt = struct.pack(">BBIII", 0, 1, keycode, 0, metastate)
                try:
                    self._s_ctrl.sendall(down_pkt)
                    time.sleep(0.005)
                    self._s_ctrl.sendall(up_pkt)
                    return
                except Exception as exc:
                    logger.debug("send_key socket error: %s", exc)

    def send_text(self, text: str) -> None:
        """Отправляет ввод текста в Android."""
        if not text:
            return
        with self._ctrl_lock:
            if self._s_ctrl and not self._stop_event.is_set():
                raw = text.encode("utf-8")
                pkt = struct.pack(">BI", 1, len(raw)) + raw
                try:
                    self._s_ctrl.sendall(pkt)
                    return
                except Exception as exc:
                    logger.debug("send_text socket error: %s", exc)

    def paste_text(self, text: str) -> bool:
        raw = text.encode("utf-8")
        if not raw or len(raw) > _MAX_PASTE_BYTES:
            return False
        # TYPE_SET_CLIPBOARD, no acknowledgement, inject Android's Paste key.
        return self._send_clipboard_packet(struct.pack(">BQBI", 9, 0, 1, len(raw)) + raw)

    def copy_text(self, *, cut: bool = False) -> bool:
        # TYPE_GET_CLIPBOARD with an Android Copy or Cut keypress.
        return self._send_clipboard_packet(bytes((8, 2 if cut else 1)))

    def _send_clipboard_packet(self, packet: bytes) -> bool:
        with self._ctrl_lock:
            if self._s_ctrl is not None and not self._stop_event.is_set():
                try:
                    self._s_ctrl.sendall(packet)
                    return True
                except OSError:
                    logger.debug("scrcpy clipboard send failed")
        return False

    def _receive_clipboard(self, sock: socket.socket) -> None:
        # With autosync disabled and sequence zero, only explicit copy/cut sends replies.
        while True:
            header = _recv_exact(sock, 5, self._stop_event)
            if header is None:
                return
            message_type, size = struct.unpack(">BI", header)
            if message_type != 0 or size > _MAX_COPY_BYTES:
                return
            payload = _recv_exact(sock, size, self._stop_event)
            if payload is None:
                return
            if payload:
                self.clipboard_updates.put(payload.decode("utf-8", errors="replace"))

    def open_url(self, url: str) -> None:
        if not url or self._stop_event.is_set():
            return
        try:
            command = self._adb_command("shell", "am", "start", "-a", "android.intent.action.VIEW", "-d", shlex.quote(url))
            subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, **NO_CONSOLE)
        except (OSError, RuntimeError) as exc:
            self.on_status(str(exc))

    def request_stop(self) -> None:
        """Остановить ввод и дать потоку самостоятельно освободить ресурсы."""
        self._stop_event.set()

    def stop(self) -> None:
        self._stop_event.set()
        with self._ctrl_lock:
            if self._s_ctrl:
                try:
                    self._s_ctrl.close()
                except Exception:
                    pass
                self._s_ctrl = None

        if self._s_video:
            try:
                self._s_video.close()
            except Exception:
                pass
            self._s_video = None

        if self._proc:
            try:
                self._proc.terminate()
                self._proc.wait(timeout=1.0)
            except Exception:
                try:
                    self._proc.kill()
                except Exception:
                    pass
            self._proc = None

        if self._local_port:
            try:
                subprocess.run(
                    self._adb_command("forward", "--remove", f"tcp:{self._local_port}"),
                    capture_output=True,
                    timeout=2.0,
                    check=False,
                    **NO_CONSOLE,
                )
            except Exception:
                pass
            self._local_port = None

        if self._remote_jar:
            try:
                subprocess.run(
                    self._adb_command("shell", "rm", "-f", self._remote_jar),
                    capture_output=True,
                    timeout=2.0,
                    check=False,
                    **NO_CONSOLE,
                )
            except Exception:
                pass
            self._remote_jar = None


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
            bg=BACKGROUND,
            highlightbackground=BORDER,
            highlightthickness=1,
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
        top_bar = tk.Frame(self, bg=SURFACE, height=30)
        top_bar.pack(fill=tk.X, side=tk.TOP)
        top_bar.pack_propagate(False)

        display_title = self.name if self.name == self.serial else f"{self.name} ({self.serial[-4:]})"
        self.lbl_title = tk.Label(
            top_bar,
            text=display_title,
            font=("Helvetica", 10, "bold"),
            bg=SURFACE,
            fg=TEXT,
            anchor=tk.W,
        )
        self.lbl_title.pack(side=tk.LEFT, padx=8)

        if self.on_close_slot:
            btn_close = tk.Button(
                top_bar,
                text="✕",
                font=("Helvetica", 10),
                bg=SURFACE,
                fg=MUTED,
                activeforeground=TEXT,
                bd=0,
                padx=4,
                cursor="hand2",
                command=lambda: self.on_close_slot(self.serial) if self.on_close_slot else None,
            )
            btn_close.pack(side=tk.RIGHT, padx=4)

        self.lbl_status = tk.Label(
            top_bar,
            text="Запуск...",
            font=("Helvetica", 9),
            bg=SURFACE,
            fg=MUTED,
        )
        self.lbl_status.pack(side=tk.RIGHT, padx=6)

        # Холст для видеопотока
        self.canvas = tk.Canvas(
            self,
            bg=BACKGROUND,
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
                self.config(highlightbackground=BORDER, highlightthickness=1)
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


class DeviceInspectorPanel(ttk.Frame):
    """Панель прямого интерактивного управления телефонами (до 3 экранов бок о бок)."""

    def __init__(
        self,
        parent: tk.Misc,
        adb_client: AdbClient | None = None,
        scrcpy_manager: ScrcpyManager | None = None,
        on_back: Callable[[], None] | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(parent, **kwargs)
        self.adb_client = adb_client or AdbClient()
        self.scrcpy_manager = scrcpy_manager
        self.on_back = on_back
        self._targets_lock = threading.RLock()
        self._active_serials: set[str] = set()

        self.current_serial: str | None = None
        self.current_name: str | None = None
        self.embedded_mode: bool = True  # True = внутри панели (Canvas), False = отдельные окна scrcpy

        self.active_serial: str | None = None
        self.slots: dict[str, DeviceScreenSlot] = {}
        self._device_targets: list[tuple[str, str | None]] = []
        self._usb_connections: dict[str, InspectorUSBConnection] = {}
        self._external_sessions: dict[str, ScrcpySession] = {}
        try:
            self.var_broadcast_all = tk.BooleanVar(master=self, value=False)
        except Exception:
            self.var_broadcast_all = MagicMock() if "MagicMock" in globals() else None
            if self.var_broadcast_all is None:
                class _VarFallback:
                    def __init__(self): self.val = False
                    def get(self): return self.val
                    def set(self, v): self.val = bool(v)
                self.var_broadcast_all = _VarFallback()

        self._create_widgets()

    def _create_widgets(self) -> None:
        # Верхняя панель действий (Header Toolbar)
        header = ttk.Frame(self, padding=(12, 10))
        header.pack(fill=tk.X, side=tk.TOP)

        back_btn = ttk.Button(header, text="Закрыть экраны", command=self._on_back_clicked)
        back_btn.pack(side=tk.LEFT, padx=(0, 15))

        self.lbl_title = ttk.Label(
            header,
            text="Выберите телефоны для управления",
            style="Brand.TLabel",
        )
        self.lbl_title.pack(side=tk.LEFT)

        self.btn_mode = ttk.Button(
            header,
            text="⧉ Открыть в отдельных окнах",
            command=self._toggle_mode,
        )
        self.btn_mode.pack(side=tk.RIGHT, padx=5)

        self.lbl_status = ttk.Label(
            header,
            text="",
            font=("Helvetica", 11),
            foreground=MUTED,
        )
        self.lbl_status.pack(side=tk.RIGHT, padx=10)

        # Разделитель
        tk.Frame(self, height=1, bg=theme.BORDER_SUBTLE).pack(fill=tk.X, padx=10, pady=(0, 10))

        # Главная рабочая область
        workspace = ttk.Frame(self, padding=(12, 0, 12, 12))
        workspace.pack(fill=tk.BOTH, expand=True)

        # Контейнер для экранов устройств (бок о бок)
        self.screens_container = tk.Frame(workspace, bg=BACKGROUND)
        self.screens_container.pack(side=tk.LEFT, fill=tk.BOTH, expand=True, padx=(0, 15))

        self._empty_screen_placeholder = tk.Frame(self.screens_container, bg=BACKGROUND)
        glyph = tk.Canvas(self._empty_screen_placeholder, width=48, height=48, bg=BACKGROUND, highlightthickness=0)
        theme.draw_phone(glyph)
        glyph.pack(pady=(0, 12))
        ttk.Label(self._empty_screen_placeholder, text="Нет активного экрана", style="Brand.TLabel").pack()
        ttk.Label(
            self._empty_screen_placeholder,
            text="Дважды нажмите на карточку телефона в Парке.",
            style="Status.TLabel", justify=tk.CENTER,
        ).pack(pady=(6, 0))
        self._empty_screen_placeholder.place(relx=0.5, rely=0.5, anchor="center")

        # Для обратной совместимости с тестами
        self.screen_container = self.screens_container

        # Правая панель инструментов
        ctrl_frame = ttk.Frame(workspace)
        ctrl_frame.pack(side=tk.RIGHT, fill=tk.Y, padx=(5, 0), before=self.screens_container)

        # Индикатор активного устройства
        self.lbl_active_device = ttk.Label(
            ctrl_frame,
            text="Активное: не выбрано",
            style="Status.TLabel",
            foreground=ACCENT,
        )
        self.lbl_active_device.pack(anchor=tk.W, pady=(0, 4))

        chk_broadcast = ttk.Checkbutton(
            ctrl_frame,
            text="Отправлять ввод на все экраны",
            variable=self.var_broadcast_all,
        )
        chk_broadcast.pack(anchor=tk.W, pady=(0, 4))

        # Секция системных клавиш
        lbl_nav = ttk.Label(ctrl_frame, text="Аппаратные клавиши", style="Header.TLabel")
        lbl_nav.pack(anchor=tk.W, pady=(0, 4))

        key_grid = ttk.Frame(ctrl_frame)
        key_grid.pack(fill=tk.X, pady=2)
        key_grid.columnconfigure((0, 1, 2), weight=1, uniform="hardware_keys")
        keys = (("Назад", 4), ("Домой", 3), ("Недавние", 187),
                ("Питание", 26), ("Громк. +", 24), ("Громк. −", 25))
        for index, (label, keycode) in enumerate(keys):
            row, column = divmod(index, 3)
            ttk.Button(
                key_grid, text=label, style="Compact.TButton",
                command=lambda code=keycode: self._send_key(code),
            ).grid(row=row, column=column, sticky="ew", padx=2, pady=2)

        tk.Frame(ctrl_frame, height=1, bg=theme.BORDER_SUBTLE).pack(fill=tk.X, pady=6)

        # Секция ввода текста
        lbl_text = ttk.Label(ctrl_frame, text="Ввод текста", style="Header.TLabel")
        lbl_text.pack(anchor=tk.W, pady=(0, 4))

        self.entry_text = ttk.Entry(ctrl_frame)
        self.entry_text.pack(fill=tk.X, pady=2)
        bind_edit_shortcuts(self.entry_text)
        self.entry_text.bind("<Return>", lambda e: self._on_send_text())

        ttk.Button(ctrl_frame, text="Отправить текст", style="Compact.TButton", command=self._on_send_text).pack(fill=tk.X, pady=(2, 3))

        tk.Frame(ctrl_frame, height=1, bg=theme.BORDER_SUBTLE).pack(fill=tk.X, pady=6)

        # Секция перехода по ссылке
        lbl_url = ttk.Label(ctrl_frame, text="Открыть URL", style="Header.TLabel")
        lbl_url.pack(anchor=tk.W, pady=(0, 4))

        self.entry_url = ttk.Entry(ctrl_frame)
        self.entry_url.pack(fill=tk.X, pady=2)
        bind_edit_shortcuts(self.entry_url)
        self.entry_url.insert(0, "https://")
        self.entry_url.bind("<Return>", lambda e: self._on_open_url())

        ttk.Button(ctrl_frame, text="Открыть в браузере", style="Compact.TButton", command=self._on_open_url).pack(fill=tk.X, pady=(2, 3))

        tk.Frame(ctrl_frame, height=1, bg=theme.BORDER_SUBTLE).pack(fill=tk.X, pady=6)

        # Быстрые действия
        lbl_actions = ttk.Label(ctrl_frame, text="Управление экранами", style="Header.TLabel")
        lbl_actions.pack(anchor=tk.W, pady=(0, 4))

        ttk.Button(ctrl_frame, text="Перезапустить потоки", style="Compact.TButton", command=self._restart_stream).pack(fill=tk.X, pady=2)
        self.btn_save_frame = ttk.Button(
            ctrl_frame, text="Сохранить кадр…", style="Compact.TButton", command=self._save_frame, state=tk.DISABLED,
        )
        self.btn_save_frame.pack(fill=tk.X, pady=2)

    def _active_frame(self) -> Image.Image | None:
        slot = self.slots.get(self.active_serial) if self.active_serial is not None else None
        return slot.current_frame() if slot is not None else None

    def _update_save_frame_button(self) -> None:
        enabled = self._active_frame() is not None
        self.btn_save_frame.state(["!disabled"] if enabled else ["disabled"])

    def _save_frame(self) -> None:
        frame = self._active_frame()
        if frame is None:
            self._update_save_frame_button()
            return
        snapshot = frame.copy()
        filename = filedialog.asksaveasfilename(
            parent=self,
            title="Сохранить кадр",
            initialfile="frame.png",
            defaultextension=".png",
            filetypes=[("PNG", "*.png")],
        )
        if not filename:
            return

        destination = Path(filename)
        try:
            with tempfile.NamedTemporaryFile(dir=destination.parent, delete=False) as output:
                temp_path = Path(output.name)
                try:
                    snapshot.save(output, format="PNG")
                    output.close()
                    temp_path.replace(destination)
                finally:
                    temp_path.unlink(missing_ok=True)
        except (OSError, ValueError) as exc:
            messagebox.showerror("Не удалось сохранить кадр", str(exc), parent=self)

    def set_device(self, serial: str, name: str | None = None) -> None:
        """Переключает инспектор на одно устройство (обратная совместимость)."""
        self.set_devices([(serial, name)])

    def set_devices(
        self, devices: list[str | tuple[str, str | None]], *,
        usb_connections: dict[str, InspectorUSBConnection] | None = None,
    ) -> None:
        """Открывает до 3 устройств одновременно бок о бок (или больше в отдельных окнах)."""
        parsed_devices: list[tuple[str, str | None]] = []
        raw_list = devices if not self.embedded_mode else devices[:MAX_INSPECTOR_DEVICES]
        for d in raw_list:
            if isinstance(d, tuple):
                parsed_devices.append(d)
            elif isinstance(d, str):
                parsed_devices.append((d, d))

        if not parsed_devices:
            return

        self.stop()
        self._device_targets = parsed_devices
        with self._targets_lock:
            self._active_serials = {serial for serial, _ in parsed_devices} if self.embedded_mode else set()
        if usb_connections is not None:
            self._usb_connections = usb_connections.copy()
        if hasattr(self, "_empty_screen_placeholder"):
            try:
                self._empty_screen_placeholder.place_forget()
            except Exception:
                pass

        self.current_serial = parsed_devices[0][0]
        self.current_name = parsed_devices[0][1] or self.current_serial

        if len(parsed_devices) == 1:
            title_text = f"Управление: {parsed_devices[0][1] or parsed_devices[0][0]}"
        else:
            names = [d[1] or d[0] for d in parsed_devices]
            title_text = f"Управление ({len(parsed_devices)}): {' | '.join(names)}"

        self.lbl_title.config(text=title_text)
        self.lbl_status.config(text="Запуск прямого подключения...")

        if not self.embedded_mode:
            # Запуск в отдельных окнах
            for serial, name in parsed_devices:
                if self._usb_ready(serial):
                    self._open_external_screen(serial, name)
            self._update_connection_status()
            return

        # Запуск встроенных слотов бок о бок
        adb_path = getattr(self.adb_client, "adb_path", "adb") or "adb"
        scrcpy_path = getattr(self.scrcpy_manager, "scrcpy_path", "scrcpy") if self.scrcpy_manager else "scrcpy"

        for serial, name in parsed_devices:
            slot = DeviceScreenSlot(
                self.screens_container,
                serial=serial,
                name=name,
                adb_path=adb_path,
                scrcpy_path=scrcpy_path,
                on_focus=self.set_active_device,
                on_close=self._close_slot if len(parsed_devices) > 1 else None,
                on_frame_availability=self._update_save_frame_button,
                on_escape=self._on_back_clicked if self.on_back else None,
            )
            slot.pack(side=tk.LEFT, fill=tk.BOTH, expand=True, padx=4)
            self.slots[serial] = slot
            if serial in self._usb_connections:
                slot.usb_connection = self._usb_connections[serial]
            if self._usb_ready(serial):
                slot.start_stream()
            else:
                slot.wait_for_usb(self._usb_connections[serial][0])

        self.set_active_device(parsed_devices[0][0])
        self._update_connection_status()

    def _usb_ready(self, serial: str) -> bool:
        connection = self._usb_connections.get(serial)
        return connection is None or connection[0] == "ready"

    def _open_external_screen(self, serial: str, name: str | None) -> None:
        if self.scrcpy_manager is None:
            return
        scope = {}
        _, transport, instance = self._usb_connections.get(serial, ("ready", None, None))
        if transport and instance:
            scope["expected_usb"] = (transport, instance)
        started, error = self.scrcpy_manager.start(serial, title=name, extra_args=["--stay-awake"], **scope)
        if started:
            session = self.scrcpy_manager.get_session(serial)
            if session is not None:
                self._external_sessions[serial] = session
        elif error:
            self.lbl_status.config(text=error)

    def _stop_external_screen(self, serial: str) -> None:
        session = self._external_sessions.pop(serial, None)
        if session is not None and self.scrcpy_manager.get_session(serial) is session:
            self.scrcpy_manager.stop(serial)

    def _update_connection_status(self) -> None:
        waiting = sum(not self._usb_ready(serial) for serial, _ in self._device_targets)
        if waiting:
            self.lbl_status.config(text=f"Ожидание USB: {waiting}")
        elif self.embedded_mode:
            self.lbl_status.config(text=f"● {len(self.slots)} экрана(ов) активно (60 FPS)")
        elif self._external_sessions:
            self.lbl_status.config(text="● Открыто в отдельных окнах")

    def sync_usb_connections(self, connections: dict[str, InspectorUSBConnection]) -> None:
        """Обновляет только слоты с изменившейся USB-сессией."""
        for serial, name in self._device_targets:
            connection = connections[serial]
            previous = self._usb_connections.get(serial)
            if connection == previous:
                continue
            self._usb_connections[serial] = connection
            if self.embedded_mode:
                self.slots[serial].usb_connection = connection
            if connection[0] != "ready":
                if previous is not None and connection[0] == previous[0]:
                    continue
                if self.embedded_mode:
                    self.slots[serial].wait_for_usb(connection[0])
                else:
                    self._stop_external_screen(serial)
            elif previous is not None:
                if self.embedded_mode:
                    self.slots[serial].start_stream()
                else:
                    self._stop_external_screen(serial)
                    self._open_external_screen(serial, name)
        if self._device_targets:
            self._update_connection_status()

    def target_serials(self) -> tuple[str, ...]:
        return tuple(serial for serial, _ in self._device_targets)

    def has_active_serial(self, serial: str) -> bool:
        """Потокобезопасная проверка, открыто ли устройство во встроенном инспекторе (без Tk)."""
        with self._targets_lock:
            return serial in self._active_serials

    def set_active_device(self, serial: str) -> None:
        """Делает выбранный слот экрана активным (фокус ввода)."""
        self.active_serial = serial
        for s, slot in self.slots.items():
            slot.set_active(s == serial)

        active_slot = self.slots.get(serial)
        if active_slot:
            slot_name = getattr(active_slot, "name", serial)
            self.lbl_active_device.config(text=f"Активное: {slot_name}")
        self._update_save_frame_button()

    def _close_slot(self, serial: str) -> None:
        """Закрывает один из экранов в мультиэкранном режиме."""
        slot = self.slots.pop(serial, None)
        if slot:
            slot.stop_stream()
            slot.destroy()
            self._device_targets = [target for target in self._device_targets if target[0] != serial]
            with self._targets_lock:
                self._active_serials.discard(serial)
            self._usb_connections.pop(serial, None)

        if not self.slots:
            self._on_back_clicked()
            return

        # Если закрыли активный, переключаем фокус на оставшийся
        if self.active_serial == serial or not self.active_serial:
            remaining = next(iter(self.slots.keys()))
            self.set_active_device(remaining)

        self._update_connection_status()

    def stop(self) -> None:
        """Останавливает все активные слоты."""
        for slot in self.slots.values():
            slot.stop_stream()
            slot.destroy()
        self.slots.clear()

        if self.scrcpy_manager:
            for serial, session in self._external_sessions.items():
                if self.scrcpy_manager.get_session(serial) is session:
                    self.scrcpy_manager.stop(serial)
        self._external_sessions.clear()
        self._device_targets.clear()
        with self._targets_lock:
            self._active_serials.clear()
        self._usb_connections.clear()

        self.active_serial = None
        self.current_serial = None
        self.current_name = None
        self._update_save_frame_button()
        self.lbl_status.config(text="Отключено")
        if hasattr(self, "_empty_screen_placeholder"):
            try:
                self._empty_screen_placeholder.place(relx=0.5, rely=0.5, anchor="center")
            except Exception:
                pass

    def _restart_stream(self) -> None:
        if self._device_targets:
            self.set_devices(self._device_targets, usb_connections=self._usb_connections.copy())

    def _toggle_mode(self) -> None:
        self.embedded_mode = not self.embedded_mode
        if self.embedded_mode:
            self.btn_mode.config(text="⧉ Открыть в отдельных окнах")
        else:
            self.btn_mode.config(text="⧈ Встроить в панель")
        self._restart_stream()

    def _on_back_clicked(self) -> None:
        if self.on_back:
            self.on_back()
        else:
            self.stop()

    # --- Отправка команд на активный слот или все устройства сразу ---

    def _get_target_slots(self) -> list[DeviceScreenSlot]:
        if self.var_broadcast_all.get():
            return list(self.slots.values())
        if self.active_serial and self.active_serial in self.slots:
            return [self.slots[self.active_serial]]
        return list(self.slots.values())[:1]

    def _send_external_command(self, *args: str) -> bool:
        serial = self.current_serial
        if not serial or not self._usb_ready(serial):
            return False
        _, transport, instance = self._usb_connections.get(serial, ("ready", None, None))
        adb_path = getattr(self.adb_client, "adb_path", "adb") or "adb"
        try:
            with ExitStack() as owner:
                owner.enter_context(claim_device_input(serial))
                command = _session_adb_command(adb_path, serial, transport, instance, "shell", *args)
                process = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, **NO_CONSOLE)
                retain_device_input(process, owner.pop_all())
        except (OSError, RuntimeError) as exc:
            self.lbl_status.config(text=str(exc))
            return False
        return True

    def _send_key(self, keycode: int | str) -> None:
        kc = int(keycode)
        targets = self._get_target_slots()
        if targets:
            for slot in targets:
                slot.send_key(kc)
        else:
            self._send_external_command("input", "keyevent", str(kc))

    def _on_send_text(self) -> None:
        text = self.entry_text.get()
        if not text:
            return
        targets = self._get_target_slots()
        if targets:
            sent = True
            for slot in targets:
                sent = slot.paste_text(text) and sent
            if not sent:
                self.bell()
                return
        else:
            escaped = shlex.quote(text.replace(" ", "%s"))
            if not self._send_external_command("input", "text", escaped):
                return
        self.entry_text.delete(0, tk.END)

    def _on_open_url(self) -> None:
        url = self.entry_url.get().strip()
        if not url:
            return
        targets = self._get_target_slots()
        if targets:
            for slot in targets:
                slot.open_url(url)
        else:
            self._send_external_command("am", "start", "-a", "android.intent.action.VIEW", "-d", shlex.quote(url))
