"""Встроенный интерактивный экран устройств DroidHub Desktop (Device Inspector)."""

from __future__ import annotations

import shlex
import subprocess
import tempfile
import threading
import tkinter as tk
from contextlib import ExitStack
from pathlib import Path
from tkinter import filedialog, messagebox, ttk
from typing import Any, Callable

from PIL import Image

from desktop import theme
from desktop.adb_client import AdbClient
from desktop.device_input import claim_device_input, retain_device_input
from desktop.device_screen_slot import DeviceScreenSlot, InspectorUSBConnection
from desktop.edit_shortcuts import bind_edit_shortcuts
from desktop.inspector_stream import InteractiveStreamWorker as InteractiveStreamWorker
from desktop.inspector_stream import _session_adb_command
from desktop.process_flags import NO_CONSOLE
from desktop.scrcpy_manager import ScrcpyManager, ScrcpySession
from desktop.theme import ACCENT, BACKGROUND, MUTED

MAX_INSPECTOR_DEVICES: int = 3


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
        self.var_broadcast_all = tk.BooleanVar(master=self, value=False)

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
