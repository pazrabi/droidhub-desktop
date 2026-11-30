"""Видеопоток и канал управления scrcpy для одного устройства."""

from __future__ import annotations

import logging
import secrets
import shlex
import socket
import struct
import subprocess
import threading
import time
from contextlib import ExitStack
from pathlib import Path
from queue import SimpleQueue
from typing import Callable

from PIL import Image

from desktop.adb_server_instance import local_adb_server_instance
from desktop.device_input import DeviceInputBusyError, claim_device_input
from desktop.input_journal import InputJournalError
from desktop.process_flags import NO_CONSOLE
from desktop.readiness_scenario import ProbeError
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.scrcpy_video import PACKET_FLAG_CONFIG, SCRCPY_VERSION_PIN, _recv_exact

try:
    import av
except ImportError:
    av = None


logger = logging.getLogger("droidhub.device_inspector")

_MAX_PASTE_BYTES = (1 << 18) - 14

_MAX_COPY_BYTES = (1 << 18) - 5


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
