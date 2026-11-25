"""Компонент сетки предварительного просмотра экранов USB-устройств DroidHub."""

from __future__ import annotations

from dataclasses import dataclass, replace
import logging
import sys
import tkinter as tk
from tkinter import messagebox, simpledialog, ttk
from typing import Any, Callable, Sequence

from desktop import theme
from desktop.adb_client import DeviceInfo, is_network_serial
from desktop.device_group_panel import DeviceGroupPanel
from desktop.device_groups import DeviceGroupError, DeviceGroupStore
from desktop.link_service import is_valid_usb_device
from desktop.park_card_header import ParkCardHeader
from desktop.park_inventory import ParkDevice
from desktop.park_screen_selection import plan_screen_open
from desktop.park_view import DeviceRow, GroupManagerDialog
from desktop.usb_preview import MAX_CONCURRENT_DEVICES, _device_connection_key

logger = logging.getLogger(__name__)

FILTER_LABELS = {"all": "Все", "ready": "Готовы", "not_ready": "Не готовы"}

UNAUTHORIZED_INSTRUCTION: str = "Разблокируйте устройство и разрешите отладку по USB"

# Размеры портретной области и слота карточки
PREVIEW_WIDTH = 132
PREVIEW_HEIGHT = 270
CARD_SLOT_WIDTH = 154


class _TreeAdapter:
    """Адаптер совместимости с API ttk.Treeview для внешних тестов и инспектора."""

    def __init__(self, grid: PreviewGrid) -> None:
        self._grid = grid
        self._handlers: dict[str, list[Callable]] = {}
        self._focused_item: str | None = None
        self._selection: tuple[str, ...] = ()

    def selection(self) -> tuple[str, ...]:
        if self._selection:
            return self._selection
        if self._focused_item:
            return (self._focused_item,)
        serials = self._grid.selected_serials()
        return tuple(serials)

    def selection_set(self, *serials: str) -> None:
        self._selection = tuple(serials)
        if serials:
            self._focused_item = serials[0]
        self._trigger("<<TreeviewSelect>>")

    def focus_set(self) -> None:
        self._grid.focus_set()

    def focus(self, item: str | None = None) -> str:
        if item:
            self._focused_item = item
            if not self._selection:
                self._selection = (item,)
            self._trigger("<<TreeviewSelect>>")
        if self._focused_item:
            return self._focused_item
        if self._selection:
            return self._selection[0]
        serials = self._grid.selected_serials()
        return serials[0] if serials else ""

    def bind(self, sequence: str, func: Callable, add: str | None = None) -> None:
        self._handlers.setdefault(sequence, []).append(func)

    def _trigger(self, sequence: str) -> None:
        for h in self._handlers.get(sequence, []):
            try:
                h(None)
            except Exception:
                pass

    def get_children(self, item: str = "") -> tuple[str, ...]:
        return tuple(d.serial for d in self._grid.all_devices())

    def item(self, item_id: str) -> dict[str, Any]:
        dev = self._grid.get_device(item_id)
        if dev is None:
            return {"values": []}
        serial = getattr(dev, "serial", getattr(dev, "device_id", str(item_id)))
        model = getattr(dev, "model_display", getattr(dev, "model", ""))
        status = getattr(dev, "state_display", getattr(dev, "status", ""))
        return {"values": [serial, model, "USB", status]}


class PreviewCard(tk.Frame):
    """Карточка отдельного USB-устройства с экраном предварительного просмотра."""

    def __init__(
        self,
        master: tk.Misc,
        device: DeviceInfo,
        *,
        on_toggle: Callable[[str], None],
        on_double_click: Callable[[str], None],
    ) -> None:
        super().__init__(
            master,
            bg=theme.SURFACE,
            highlightbackground=theme.BORDER,
            highlightcolor="#60A5FA",
            highlightthickness=1,
            bd=0,
            padx=5,
            pady=5,
        )
        self._device = device
        self._on_toggle = on_toggle
        self._on_double_click = on_double_click
        self._is_selected = False
        self._photo_ref: tk.PhotoImage | None = None
        self._preview_source: str | None = None
        self._has_active_data: bool = False
        self._custom_name: str | None = None
        self._has_usb: bool = True
        self._has_hub: bool = False
        self._hub_status: str | None = None
        self._battery: int | None = None
        self._header_snapshot: tuple[str, str, bool, bool, bool, bool] | None = None
        self._last_placeholder_text: str | None = None
        self._labels_muted: bool | None = None

        self._create_widgets()
        self._bind_events()

    @property
    def serial(self) -> str:
        return self._device.serial

    @property
    def device(self) -> DeviceInfo:
        return self._device

    @property
    def is_selected(self) -> bool:
        return self._is_selected

    @property
    def has_frame(self) -> bool:
        return self._photo_ref is not None

    @property
    def preview_source(self) -> str | None:
        return self._preview_source

    @property
    def source_text(self) -> str:
        return self._preview_status()[0]

    @property
    def custom_name(self) -> str | None:
        return self._custom_name

    @property
    def name(self) -> str | None:
        return self._custom_name

    @property
    def status(self) -> str:
        device = self._device
        state_raw = getattr(device, "state", "").lower()
        if state_raw in ("offline", "disconnected"):
            return "Нет связи"
        if device.is_ready:
            return "Готов · USB" if getattr(self, "_has_usb", True) else "Готов"
        if state_raw == "unauthorized":
            return "Требуется подтверждение"
        return device.state_display or "Не готов"

    @property
    def battery(self) -> int | None:
        return self._battery

    @property
    def unauthorized_text(self) -> str:
        return UNAUTHORIZED_INSTRUCTION

    def set_battery(self, battery: int | None) -> None:
        if battery == self._battery:
            return
        self._battery = battery
        self._battery_label.configure(text=f"{battery}%" if battery is not None else "")

    def set_routes(
        self,
        *,
        has_usb: bool = True,
        has_hub: bool = False,
        hub_status: str | None = None,
    ) -> None:
        self._has_usb = has_usb
        self._has_hub = has_hub
        self._hub_status = hub_status
        self._update_header()

    def _create_widgets(self) -> None:
        self._header = ParkCardHeader(
            self,
            on_toggle=self._on_check_clicked,
            bg=theme.SURFACE,
            text_color=theme.TEXT,
            muted_color=theme.MUTED,
            usb_color=theme.TEXT,
            hub_color="#60A5FA",
            border_color=theme.BORDER,
        )
        self._header.pack(fill=tk.X, padx=2, pady=(0, 4))
        self._update_header()

        # Портретное место фиксированного размера около 132x270 (Phone screen bezel)
        self._preview_frame = tk.Frame(
            self,
            width=PREVIEW_WIDTH,
            height=PREVIEW_HEIGHT,
            bg=theme.RECESS,
            highlightthickness=1,
            highlightbackground=theme.PHONE_BEZEL,
            bd=0,
        )
        self._preview_frame.pack_propagate(False)
        self._preview_frame.pack(padx=2, pady=2)

        # Phone notch / speaker simulation
        self._speaker_notch = tk.Frame(
            self._preview_frame,
            width=26,
            height=3,
            bg="#222B3D",
            bd=0,
        )
        self._speaker_notch.place(relx=0.5, y=5, anchor="n")

        # Bottom home indicator pill simulation
        self._home_indicator = tk.Frame(
            self._preview_frame,
            width=36,
            height=2,
            bg="#2A3245",
            bd=0,
        )
        self._home_indicator.place(relx=0.5, rely=0.97, anchor="s")

        self._preview_label = tk.Label(
            self._preview_frame,
            bg=theme.RECESS,
            fg=theme.MUTED,
            text=self._placeholder_text(),
            font=theme.SMALL_FONT,
            bd=0,
            highlightthickness=0,
            justify="center",
            wraplength=PREVIEW_WIDTH - 16,
        )
        self._preview_label.place(relx=0.5, rely=0.5, anchor="center")

        # Нижняя панель: подпись модели и серийный номер
        self._footer = tk.Frame(self, bg=theme.SURFACE)
        self._footer.pack(fill=tk.X, padx=2, pady=(4, 2))

        self._labels_muted = not self._device.is_ready
        self._model_label = tk.Label(
            self._footer,
            text=self._device.model_display,
            font=theme.BOLD_FONT,
            fg=theme.MUTED if self._labels_muted else theme.TEXT,
            bg=theme.SURFACE,
            anchor="w",
        )
        self._model_label.pack(fill=tk.X)

        self._serial_label = tk.Label(
            self._footer,
            text=self._device.serial,
            font=theme.MONO_FONT,
            fg=theme.MUTED,
            bg=theme.SURFACE,
            anchor="w",
        )
        self._battery_label = tk.Label(
            self._footer, font=theme.SMALL_FONT, fg=theme.MUTED, bg=theme.SURFACE,
        )
        self._battery_label.pack(side=tk.RIGHT)
        self._serial_label.pack(side=tk.LEFT, fill=tk.X, expand=True)
        self._footer.configure(height=self._model_label.winfo_reqheight() + self._serial_label.winfo_reqheight())
        self._footer.pack_propagate(False)

    def _bind_events(self) -> None:
        # Двойной клик по любому элементу карточки (кроме чекбокса)
        for w in (
            self,
            self._header,
            self._header.status_label,
            self._preview_frame,
            self._preview_label,
            self._speaker_notch,
            self._home_indicator,
            self._footer,
            self._model_label,
            self._serial_label,
        ):
            w.bind("<Double-Button-1>", lambda e: self._on_double_click(self.serial))
            w.config(cursor="hand2")

        # Hover highlight for modern tactile feel
        self.bind("<Enter>", self._on_mouse_enter, add="+")
        self.bind("<Leave>", self._on_mouse_leave, add="+")

    def _on_mouse_enter(self, _event: tk.Event) -> None:
        if not self._is_selected:
            self.config(highlightbackground="#334155")

    def _on_mouse_leave(self, _event: tk.Event) -> None:
        if not self._is_selected:
            self.config(highlightbackground=theme.BORDER)

    def _on_check_clicked(self) -> None:
        self._on_toggle(self.serial)

    def set_selected(self, selected: bool) -> None:
        """Переключает визуальное выделение карточки."""
        if self._is_selected == selected:
            return
        self._is_selected = selected
        bg = theme.SELECTED if selected else theme.SURFACE
        border = theme.ACCENT if selected else theme.BORDER
        self.config(bg=bg, highlightbackground=border, highlightthickness=1)
        self._footer.config(bg=bg)
        self._model_label.config(bg=bg)
        self._serial_label.config(bg=bg)
        self._battery_label.config(bg=bg)
        self._update_header()

    def set_custom_name(self, name: str | None) -> None:
        """Устанавливает или очищает пользовательское имя устройства с сервера."""
        normalized = name.strip() if name and name.strip() else None
        if normalized == self._custom_name:
            return
        self._custom_name = normalized
        self._update_name_labels()

    def _update_name_labels(self) -> None:
        if self._custom_name:
            self._model_label.config(text=self._custom_name)
            detail = f"{self._device.model_display} · {self._device.serial}" if self._device.model_display else self._device.serial
            self._serial_label.config(text=detail)
        else:
            self._model_label.config(text=self._device.model_display)
            self._serial_label.config(text=self._device.serial)

    def set_preview_source(self, source: str | None) -> None:
        """Устанавливает источник предпросмотра ('video'|'snapshot'|'pending'|None)."""
        if source == self._preview_source:
            return
        self._preview_source = source
        self._update_header()

    def _preview_status(self) -> tuple[str, str]:
        source = self._preview_source
        ready_color = theme.ACCENT if self._is_selected else theme.TEXT
        if not self._device.is_ready:
            text = ""
            color = theme.MUTED
        elif source == "video":
            if self._has_active_data:
                text = "Видео"
                color = ready_color
            else:
                text = "Ожидание"
                color = theme.MUTED
        elif source == "snapshot":
            if self._has_active_data:
                text = "Снимок"
                color = ready_color
            else:
                text = "Ожидание"
                color = theme.MUTED
        elif source == "pending":
            text = "Ожидание"
            color = theme.MUTED
        elif source is None:
            if self._photo_ref is not None:
                text = "Пауза"
                color = theme.MUTED
            else:
                text = ""
                color = theme.MUTED
        else:
            text = ""
            color = theme.MUTED

        return text, color

    def update_device(self, device: DeviceInfo) -> None:
        """Обновляет информацию об устройстве без пересоздания виджета."""
        prev_model = getattr(self._device, "model_display", None)
        prev_serial = getattr(self._device, "serial", None)
        self._device = device
        if getattr(device, "model_display", None) != prev_model or getattr(device, "serial", None) != prev_serial:
            self._update_name_labels()
        muted = not device.is_ready
        if muted != self._labels_muted:
            self._labels_muted = muted
            self._model_label.config(fg=theme.MUTED if muted else theme.TEXT)
        self._update_header()

        if not device.is_ready or self._photo_ref is None:
            self.clear_preview()

    def _placeholder_text(self) -> str:
        state_raw = getattr(self._device, "state", "").lower()
        if state_raw == "hub_only":
            return "Устройство Hub"
        if state_raw == "disconnected":
            return "Нет связи"
        if self._device.is_ready:
            return "Нет кадра"
        if state_raw == "unauthorized":
            return UNAUTHORIZED_INSTRUCTION
        return "Не готов"

    def _update_header(self) -> None:
        device = self._device
        state_raw = getattr(device, "state", "").lower()
        if state_raw == "hub_only":
            state, color = {
                "online": ("Онлайн", "#60A5FA"),
                "stale": ("Данные устарели", theme.MUTED),
            }.get(self._hub_status, ("Нет связи", theme.MUTED))
        elif state_raw in ("offline", "disconnected"):
            state, color = "Нет связи", theme.MUTED
        elif device.is_ready:
            preview_status, color = self._preview_status()
            state = preview_status or "Готов"
            if not preview_status:
                color = theme.ACCENT if self._is_selected else theme.TEXT
        elif state_raw == "unauthorized":
            state, color = "Нет допуска", theme.MUTED
        else:
            state_text = device.state_display or "Не готов"
            state, color = state_text.split(" (", 1)[0], theme.MUTED

        online = self._hub_status == "online"
        snapshot = (state, color, self._is_selected, self._has_usb, self._has_hub, online)
        if snapshot == self._header_snapshot:
            return
        self._header_snapshot = snapshot
        self._header.update_header(
            selected=self._is_selected,
            status=state,
            status_color=color,
            usb=self._has_usb,
            hub=self._has_hub,
            hub_online=online,
        )

    def set_photo(self, photo: tk.PhotoImage | None) -> None:
        """Устанавливает фото кадра на карточке."""
        if photo is not None and photo is self._photo_ref:
            return
        self._photo_ref = photo
        if photo is not None:
            self._has_active_data = True
            self._last_placeholder_text = None
            self._preview_label.config(image=photo, text="")
        else:
            self.clear_preview()
        self._update_header()

    def clear_preview(self) -> None:
        """Очищает кадр предпросмотра."""
        had_photo = self._photo_ref is not None or self._has_active_data
        self._photo_ref = None
        self._has_active_data = False
        text = self._placeholder_text()
        if had_photo or text != self._last_placeholder_text:
            self._last_placeholder_text = text
            self._preview_label.config(image="", text=text)
        self._update_header()


class PreviewGrid(tk.Frame):
    """Сетка предварительного просмотра USB-экранов DroidHub (главный «Парк»)."""

    def __init__(
        self,
        master: tk.Misc | None = None,
        *,
        open_devices: Callable[[list[str]], None],
        close_devices: Callable[[list[str]], None] | None = None,
        configure_proxy: Callable[[list[DeviceInfo]], None] | None = None,
        group_store: DeviceGroupStore | None = None,
        on_back: Callable[[], None] | None = None,
        on_run_script: Callable[..., None] | None = None,
        on_setup: Callable[[], None] | None = None,
        on_open_screen: Callable[[str], None] | None = None,
        on_open_selection: Callable[[list[str], str], None] | None = None,
        **kwargs,
    ) -> None:
        if not callable(open_devices):
            raise TypeError("open_devices must be callable")
        if close_devices is not None and not callable(close_devices):
            raise TypeError("close_devices must be callable or None")

        super().__init__(master, bg=theme.BACKGROUND, **kwargs)

        self._on_back = on_back
        self._open_devices = open_devices
        self._on_open_selection = on_open_selection
        self._close_devices = close_devices
        self._configure_proxy = configure_proxy
        self.on_run_script = on_run_script
        self.on_setup = on_setup
        self.on_open_screen = on_open_screen or (lambda s: open_devices([s]))
        self._group_store = group_store
        self._groups: dict[str, tuple[str, ...]] = {}
        self._last_excluded_targets: list[dict[str, str]] = []
        self._closeable_serials: set[str] = set()
        self._devices_by_serial: dict[str, DeviceInfo] = {}
        self._usb_devices: list[DeviceInfo] = []
        self._park_inventory: dict[str, ParkDevice] = {}
        self._visible_devices: list[DeviceInfo] = []
        self._cards: dict[str, PreviewCard] = {}
        self._selected_serials: set[str] = set()
        self._previews: dict[str, tk.PhotoImage] = {}
        self._columns: int = 1
        self._device_names: dict[str, str] = {}
        self._preview_sources: dict[str, str | None] = {}
        self._active_connections: dict[str, tuple[str, str | None, str | None]] = {}
        self.retain_disconnected: bool = False
        self._offline_devices: dict[str, DeviceInfo] = {}
        self._known_devices_store: dict[str, Any] = {}
        self._pixel_scroll = sys.platform == "darwin"
        self._scroll_after_id: str | None = None
        self._pending_scroll_px = 0
        self._layout_signature: tuple[tuple[str, ...], int, bool] | None = None
        self._canvas_width: int = 0
        self._listbox_snapshot: tuple[tuple[str, str, str, str], ...] | None = None

        self._create_widgets(group_store)
        self.reload_groups()

    @property
    def tree(self) -> _TreeAdapter:
        if not hasattr(self, "_tree_adapter"):
            self._tree_adapter = _TreeAdapter(self)
        return self._tree_adapter

    def _create_widgets(self, group_store: DeviceGroupStore | None) -> None:
        workspace = tk.Frame(self, bg=theme.BACKGROUND)
        workspace.pack(fill=tk.BOTH, expand=True, pady=(14, 0))

        self._left_pane = tk.Frame(
            workspace,
            bg=theme.SURFACE,
            width=246,
            highlightthickness=1,
            highlightbackground=theme.BORDER,
        )
        self._left_pane.pack_propagate(False)
        self._left_pane.pack(side=tk.LEFT, fill=tk.Y)

        if self._on_back is not None:
            btn_back = ttk.Button(
                self._left_pane,
                text="← В Парк",
                style="Quiet.TButton",
                command=self._on_back,
            )
            btn_back.pack(fill=tk.X, padx=12, pady=(10, 4))
            self.bind("<Escape>", lambda _e: self._on_back(), add="+")

        title_lbl = tk.Label(
            self._left_pane,
            text="Устройства",
            font=theme.BOLD_FONT,
            fg=theme.TEXT,
            bg=theme.SURFACE,
            anchor="w",
        )
        title_lbl.pack(fill=tk.X, padx=14, pady=(13, 4))
        self._selection_label = tk.Label(
            self._left_pane, text="Выбрано: 0", font=theme.SMALL_FONT,
            bg=theme.SURFACE, fg=theme.MUTED, anchor="w",
        )
        self._selection_label.pack(fill=tk.X, padx=14, pady=(0, 10))

        if group_store is not None:
            self._group_panel = DeviceGroupPanel(
                self._left_pane,
                store=group_store,
                get_selected=self.visible_ready_selection,
                select_serials=self.select_group,
            )
            self._group_panel.pack(fill=tk.X, padx=10, pady=(0, 10))

        list_frame = tk.Frame(self._left_pane, bg=theme.SURFACE)
        list_frame.pack(fill=tk.BOTH, expand=True, padx=10, pady=(0, 8))

        list_scroll = ttk.Scrollbar(list_frame, orient="vertical")
        self._listbox = tk.Listbox(
            list_frame,
            bg=theme.RECESS,
            fg=theme.TEXT,
            bd=0,
            relief=tk.FLAT,
            selectbackground="#1E293B",
            selectforeground=theme.TEXT,
            activestyle="dotbox",
            highlightthickness=1,
            highlightbackground=theme.BORDER,
            highlightcolor="#60A5FA",
            font=theme.SMALL_FONT,
            exportselection=False,
            takefocus=True,
            yscrollcommand=list_scroll.set,
        )
        list_scroll.config(command=self._listbox.yview)
        list_scroll.pack(side=tk.RIGHT, fill=tk.Y)
        self._listbox.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)

        self._listbox.bind("<space>", self._on_listbox_space)
        self._listbox.bind("<Return>", self._on_listbox_return)
        self._listbox.bind("<Double-Button-1>", self._on_listbox_return)
        self._listbox.bind("<Button-1>", self._on_listbox_click)

        self._open_btn = ttk.Button(
            self._left_pane,
            text="Открыть выбранные",
            style="Primary.TButton",
            state="disabled",
            command=self._on_open_selected,
        )
        self._open_btn.pack(fill=tk.X, padx=10, pady=(4, 6))
        self._open_btn.bind("<Return>", lambda e: self._open_btn.invoke())

        self._close_btn = ttk.Button(
            self._left_pane,
            text="Закрыть выбранные",
            command=self._on_close_selected,
            style="Danger.TButton",
            state="disabled",
        )
        self._close_btn.pack(fill=tk.X, padx=10, pady=(0, 6))
        self._close_btn.bind("<Return>", self._on_close_return)

        self._proxy_btn = ttk.Button(
            self._left_pane,
            text="HTTP-прокси…",
            style="Quiet.TButton",
            command=self._on_configure_proxy,
            state="disabled",
        )
        if self._configure_proxy is not None:
            self._proxy_btn.pack(fill=tk.X, padx=10, pady=(0, 10))

        self._btn_run_script_side = ttk.Button(
            self._left_pane,
            text="Запустить проверку…",
            command=self.run_script_for_selected,
        )
        self._btn_run_script_side.pack(fill=tk.X, padx=10, pady=(0, 6))

        # Хост для PhoneCardView
        self.details_host = tk.Frame(self._left_pane, bg=theme.SURFACE)
        self.details_host.pack(fill=tk.BOTH, expand=False, padx=4, pady=(2, 4))

        # Прокручиваемая сетка справа
        self._right_pane = tk.Frame(workspace, bg=theme.BACKGROUND)
        self._right_pane.pack(side=tk.RIGHT, fill=tk.BOTH, expand=True, padx=(16, 0))

        self._create_toolbar()

        yscroll_inc = 1 if self._pixel_scroll else 24
        self._canvas = tk.Canvas(
            self._right_pane,
            bg=theme.BACKGROUND,
            highlightthickness=0,
            yscrollincrement=yscroll_inc,
        )
        self._canvas_scroll = ttk.Scrollbar(self._right_pane, orient="vertical", command=self._canvas.yview)
        self._canvas.configure(yscrollcommand=self._canvas_scroll.set)

        self._canvas_scroll.pack(side=tk.RIGHT, fill=tk.Y)
        self._canvas.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)

        self._cards_container = tk.Frame(self._canvas, bg=theme.BACKGROUND)
        self._canvas_window = self._canvas.create_window((0, 0), window=self._cards_container, anchor="nw")

        # Инновационная карточка приветствия / пустого состояния
        self._empty_state = tk.Frame(
            self._canvas,
            bg=theme.SURFACE,
            highlightbackground=theme.BORDER,
            highlightthickness=1,
            padx=32,
            pady=28,
        )
        glyph = tk.Canvas(self._empty_state, width=76, height=76, bg=theme.SURFACE, highlightthickness=0)
        # Внешний контейнер со свечением
        glyph.create_rectangle(4, 4, 72, 72, fill="#121724", outline=theme.BORDER, width=1)
        # Силуэт смартфона
        glyph.create_rectangle(24, 12, 52, 60, outline=theme.ACCENT, width=1.5, fill=theme.RECESS)
        # Вырез камеры и динамик
        glyph.create_oval(36, 16, 40, 20, fill=theme.ACCENT, outline="")
        # Свечение экрана
        glyph.create_rectangle(28, 24, 48, 48, fill=theme.SELECTED, outline="#134E3E", width=1)
        # Центральный узел соединения
        glyph.create_oval(35, 33, 41, 39, fill=theme.ACCENT, outline="")
        glyph.create_line(30, 54, 46, 54, fill=theme.ACCENT_HOVER, width=1.5)
        glyph.pack(pady=(0, 14))

        self._empty_label = tk.Label(
            self._empty_state,
            bg=theme.SURFACE,
            fg=theme.TEXT,
            font=theme.TITLE_FONT,
        )
        self._empty_label.pack()

        self._empty_hint = tk.Label(
            self._empty_state,
            bg=theme.SURFACE,
            fg=theme.MUTED,
            font=theme.BODY_FONT,
            wraplength=440,
            justify="center",
        )
        self._empty_hint.pack(pady=(6, 14))

        steps_frame = tk.Frame(self._empty_state, bg=theme.SURFACE)
        steps_frame.pack(fill=tk.X, pady=(2, 0))
        for step_txt in ("🔌 1. Подключите USB", "⚙ 2. Отладка по USB", "⚡ 3. Экран 60 FPS"):
            step_lbl = tk.Label(
                steps_frame,
                text=step_txt,
                bg="#131926",
                fg=theme.ACCENT,
                font=theme.SMALL_FONT,
                padx=8,
                pady=5,
                highlightthickness=1,
                highlightbackground=theme.BORDER,
            )
            step_lbl.pack(side=tk.LEFT, padx=3, expand=True, fill=tk.X)
        self._relayout_cards()

        self._cards_container.bind("<Configure>", self._on_cards_configure)
        self._canvas.bind("<Configure>", self._on_canvas_configure)
        self._canvas.bind("<Unmap>", self._cancel_scroll, add="+")

        self._bind_scroll(self._canvas)

    def destroy(self) -> None:
        self._cancel_scroll()
        super().destroy()

    def _cancel_scroll(self, _event: tk.Event | None = None) -> None:
        if self._scroll_after_id is not None:
            self.after_cancel(self._scroll_after_id)
            self._scroll_after_id = None
        self._pending_scroll_px = 0

    def _bind_scroll(self, widget: tk.Misc) -> None:
        for sequence in ("<Button-4>", "<Button-5>", "<MouseWheel>"):
            widget.bind(sequence, self._on_mousewheel, add="+")
        for child in widget.winfo_children():
            self._bind_scroll(child)

    def _flush_scroll(self) -> None:
        self._scroll_after_id = None
        pixels = self._pending_scroll_px
        self._pending_scroll_px = 0
        if pixels:
            self._canvas.yview_scroll(pixels, "units")

    def _on_mousewheel(self, event: tk.Event) -> str | None:
        if event.num in (4, 5):
            step = 24 if self._pixel_scroll else 1
            self._canvas.yview_scroll(-step if event.num == 4 else step, "units")
        elif event.delta and self._pixel_scroll:
            self._pending_scroll_px -= event.delta
            if self._scroll_after_id is None:
                self._scroll_after_id = self.after(16, self._flush_scroll)
        elif event.delta:
            steps = max(1, abs(event.delta) // 120)
            self._canvas.yview_scroll(-steps if event.delta > 0 else steps, "units")
        else:
            return None
        return "break"

    def _on_cards_configure(self, event: tk.Event) -> None:
        self._canvas.configure(scrollregion=self._canvas.bbox("all"))

    def _on_canvas_configure(self, event: tk.Event) -> None:
        if event.width != self._canvas_width:
            self._canvas_width = event.width
            self._canvas.itemconfig(self._canvas_window, width=event.width)
        cols = max(1, event.width // CARD_SLOT_WIDTH)
        if cols != self._columns:
            self._columns = cols
            self._relayout_cards()

    def _create_toolbar(self) -> None:
        """Создает компактную панель управления над сеткой карточек."""
        heading = ttk.Frame(self._right_pane, padding=(4, 1, 4, 10))
        heading.pack(fill=tk.X)
        ttk.Label(heading, text="Экраны устройств", style="Title.TLabel").pack(side=tk.LEFT)
        self._count_label = ttk.Label(heading, text="Всего: 0", style="Status.TLabel")
        self._count_label.pack(side=tk.RIGHT)
        self._badge_attention = ttk.Label(heading, text="Внимание: 0", style="Status.TLabel")
        self._badge_attention.pack(side=tk.RIGHT, padx=(0, 12))
        self._badge_ready = ttk.Label(heading, text="Готовы по USB: 0", style="Status.TLabel")
        self._badge_ready.pack(side=tk.RIGHT, padx=(0, 12))

        self._toolbar = ttk.Frame(self._right_pane, padding=(4, 0, 0, 10))
        self._toolbar.pack(fill=tk.X)
        ttk.Label(self._toolbar, text="Поиск", style="Status.TLabel").pack(side=tk.LEFT, padx=(0, 6))

        self._search_var = tk.StringVar(self)
        self._search_entry = ttk.Entry(self._toolbar, textvariable=self._search_var, width=12)
        self._search_entry.pack(side=tk.LEFT, padx=(0, 6))
        self._search_var.trace_add("write", self._apply_filters)

        self._filter_var = tk.StringVar(self, value=FILTER_LABELS["all"])
        self._filter_combo = ttk.Combobox(
            self._toolbar, textvariable=self._filter_var, values=tuple(FILTER_LABELS.values()),
            state="readonly", width=9,
        )
        self._filter_combo.pack(side=tk.LEFT, padx=(0, 6))
        self._filter_var.trace_add("write", self._apply_filters)

        # Выбор группы в тулбаре
        self._group_var = tk.StringVar(self, value="Все устройства")
        self._group_combobox = ttk.Combobox(
            self._toolbar, textvariable=self._group_var, state="readonly", width=13,
        )
        self._group_combobox.pack(side=tk.LEFT, padx=(0, 4))
        self._group_combobox.bind("<<ComboboxSelected>>", self._on_group_combobox_selected)

        self._btn_manage_groups = ttk.Button(
            self._toolbar, text="Группы…", style="Quiet.TButton", command=self.open_group_manager,
        )
        self._btn_manage_groups.pack(side=tk.LEFT, padx=(0, 6))

        self._deselect_btn = ttk.Button(
            self._toolbar, text="Снять выбор", style="Quiet.TButton", command=self.deselect_all,
        )
        self._deselect_btn.pack(side=tk.RIGHT)
        self._select_visible_btn = ttk.Button(
            self._toolbar, text="Выбрать видимые", style="Quiet.TButton", command=self.select_visible,
        )
        self._select_visible_btn.pack(side=tk.RIGHT, padx=(6, 4))
        tk.Frame(self._right_pane, height=1, bg=theme.BORDER).pack(fill=tk.X, padx=(4, 0), pady=(0, 8))

    @property
    def visible_devices(self) -> list[DeviceInfo]:
        """Возвращает текущую проекцию видимых устройств."""
        return list(self._visible_devices)

    def set_filter(self, mode: str) -> None:
        """Устанавливает фильтр готовности."""
        self._filter_var.set(FILTER_LABELS[mode])

    def set_device_names(self, names: dict[str, str]) -> None:
        """Принимает явные имена устройств с сервера по серийным номерам."""
        self._device_names = dict(names) if names else {}
        for serial, card in self._cards.items():
            card.set_custom_name(self._card_name(serial))
        self._apply_filters()

    def set_search(self, query: str) -> None:
        """Устанавливает поиск по модели или серийному номеру."""
        self._search_var.set(query)

    def _matches_filter(self, dev: DeviceInfo, status: str, query: str) -> bool:
        is_ready = self._is_device_ready(dev)
        if status == FILTER_LABELS["ready"] and not is_ready:
            return False
        if status == FILTER_LABELS["not_ready"] and not self._needs_attention(dev):
            return False
        if not query:
            return True
        custom_name = self._card_name(dev.serial)
        return any(
            query in value.casefold()
            for value in (dev.serial, dev.model_display, dev.model or "", dev.device_code or "", custom_name)
            if value
        )

    def _apply_filters(self, *_: str) -> None:
        status = self._filter_var.get()
        query = self._search_var.get().strip().casefold()
        previous = self._visible_devices
        self._visible_devices = [
            dev for dev in self._devices_by_serial.values() if self._matches_filter(dev, status, query)
        ]
        self._update_listbox(previous)
        self._relayout_cards()
        total = len(self._devices_by_serial)
        if query or status != FILTER_LABELS["all"]:
            self._count_label.config(text=f"Показано: {len(self._visible_devices)} из {total}")
        else:
            self._count_label.config(text=f"Всего: {total}")

    def select_visible(self) -> None:
        """Выбирает только текущие видимые готовые телефоны, сохраняя скрытый выбор."""
        self._selected_serials.update(
            dev.serial for dev in self._visible_devices if self._is_device_ready(dev)
        )
        self._sync_cards_selection()
        self._update_listbox()

    def deselect_all(self) -> None:
        """Снимает выбор со всех устройств."""
        self._selected_serials.clear()
        self._sync_cards_selection()
        self._update_listbox()

    def _update_selection_label(self) -> None:
        if hasattr(self, "_selection_label"):
            self._selection_label.configure(text=f"Выбрано: {len(self._selected_serials)}")

    def select_group(self, name_or_serials: str | Sequence[str]) -> None:
        """Выбирает группу по имени или заменяет выбор видимыми готовыми устройствами из списка."""
        if isinstance(name_or_serials, str):
            name = name_or_serials
            if hasattr(self, "_group_var") and self._group_var.get() != name:
                self._group_var.set(name)
            members = self._groups.get(name) or ()
            self._selected_serials.clear()
            for s in members:
                self._selected_serials.add(s)
        else:
            members = set(name_or_serials)
            self._selected_serials = {
                device.serial for device in self._visible_devices
                if device.serial in members and self._is_device_ready(device)
            }
        self._sync_cards_selection()
        self._update_listbox()
        self._update_selection_label()

    def _sync_cards_selection(self) -> None:
        """Синхронизирует визуальное состояние чекбоксов карточек."""
        for serial, card in self._cards.items():
            card.set_selected(serial in self._selected_serials)

    @staticmethod
    def _is_usb_device(dev: Any) -> bool:
        """Проверяет, что переданное устройство является аппаратным USB."""
        if getattr(dev, "is_network", False):
            return False
        serial = getattr(dev, "serial", getattr(dev, "device_id", ""))
        if not serial or is_network_serial(serial):
            return False
        conn_type = getattr(dev, "connection_type", "") or ""
        if "сетев" in conn_type.lower() or "tcp" in conn_type.lower():
            return False
        return True

    def _is_device_ready(self, serial_or_dev: str | Any) -> bool:
        """Проверяет готовность USB-устройства."""
        if isinstance(serial_or_dev, str):
            dev = self._devices_by_serial.get(serial_or_dev)
        else:
            dev = serial_or_dev
        if dev is None:
            return False
        if hasattr(dev, "status"):
            st = str(getattr(dev, "status", ""))
            return st.startswith("Готов") or "готов" in st.lower()
        state = getattr(dev, "state", "") or ""
        return bool(getattr(dev, "is_ready", False)) and (state.strip().lower() in ("device", "готов"))

    def set_devices(self, devices: Sequence[DeviceInfo | Any]) -> None:
        """Обновляет список отображаемых устройств.

        Фильтрует только аппаратные USB-устройства.
        Сохраняет выбор и кадры при обновлении того же снимка.
        Убирает кадр при исчезновении устройства или потере готовности.
        Сбрасывает кадр при переподключении (смене соединения).
        Избегает пересоздания карточек при каждом обновлении.
        """
        if devices is None:
            devices = []

        seen_serials = set()
        filtered_usb: list[Any] = []
        for dev in devices:
            dev_serial = getattr(dev, "serial", getattr(dev, "device_id", None))
            if dev_serial and self._is_usb_device(dev) and dev_serial not in seen_serials:
                seen_serials.add(dev_serial)
                filtered_usb.append(dev)

        self._usb_devices = filtered_usb
        hub_only = [
            DeviceInfo(
                serial=item.key, state="hub_only",
                state_display=self._hub_state(item),
                is_ready=False, is_network=True, connection_type="Hub",
                model=item.model or item.name,
            )
            for item in self._park_inventory.values()
            if item.usb_serial is None
        ]
        display_devices = [*filtered_usb, *hub_only]
        current_serials = {getattr(d, "serial", getattr(d, "device_id", "")) for d in display_devices}
        new_devices_by_serial = {getattr(d, "serial", getattr(d, "device_id", "")): d for d in display_devices}
        new_connections = {getattr(d, "serial", getattr(d, "device_id", "")): _device_connection_key(d) for d in display_devices}

        # 1. Отслеживание известных устройств для get_device
        for dev in filtered_usb:
            s_id = getattr(dev, "serial", getattr(dev, "device_id", ""))
            self._known_devices_store[s_id] = dev
        for s in set(self._known_devices_store.keys()) - current_serials:
            old_dev = self._known_devices_store[s]
            self._known_devices_store[s] = DeviceInfo(
                serial=s,
                state="disconnected",
                state_display="Нет связи",
                is_ready=False,
                is_network=getattr(old_dev, "is_network", False),
                connection_type="USB",
                model=getattr(old_dev, "model", s),
                product=getattr(old_dev, "product", None),
                device_code=getattr(old_dev, "device_code", None),
                usb_info=getattr(old_dev, "usb_info", None),
            )

        # 2. Обработка отключившихся устройств
        old_serials = set(self._cards.keys())
        missing_serials = old_serials - current_serials
        for serial in tuple(missing_serials):
            if self._cards[serial].device.connection_type == "Hub":
                self._cards.pop(serial).destroy()
                self._selected_serials.discard(serial)
                missing_serials.remove(serial)
        if getattr(self, "retain_disconnected", False):
            for s in missing_serials:
                old_dev = self._devices_by_serial.get(s, self._known_devices_store.get(s))
                offline_dev = DeviceInfo(
                    serial=s,
                    state="offline",
                    state_display="Нет связи",
                    is_ready=False,
                    is_network=getattr(old_dev, "is_network", False),
                    connection_type="USB",
                    model=getattr(old_dev, "model", s),
                    product=getattr(old_dev, "product", None),
                    device_code=getattr(old_dev, "device_code", None),
                    usb_info=getattr(old_dev, "usb_info", None),
                )
                self._offline_devices[s] = offline_dev
                if s in self._cards:
                    card = self._cards[s]
                    card.update_device(offline_dev)
                    card.clear_preview()
                    card.set_preview_source(None)
                self._previews.pop(s, None)
                self._preview_sources.pop(s, None)
                self._active_connections.pop(s, None)
        else:
            for s in missing_serials:
                if s in self._cards:
                    self._cards[s].destroy()
                    del self._cards[s]
                self._previews.pop(s, None)
                self._preview_sources.pop(s, None)
                self._active_connections.pop(s, None)
                self._selected_serials.discard(s)

        # 3. Обновление devices_by_serial
        for dev in filtered_usb:
            s_id = getattr(dev, "serial", getattr(dev, "device_id", ""))
            self._offline_devices.pop(s_id, None)
        self._devices_by_serial = {getattr(d, "serial", getattr(d, "device_id", "")): d for d in display_devices}
        if getattr(self, "retain_disconnected", False):
            for s, off_dev in self._offline_devices.items():
                if s not in self._devices_by_serial:
                    self._devices_by_serial[s] = off_dev

        # 2. Обновление существующих или создание новых карточек
        for dev in display_devices:
            serial = getattr(dev, "serial", getattr(dev, "device_id", ""))
            old_conn = self._active_connections.get(serial)
            new_conn = new_connections.get(serial)
            is_reconnected = (old_conn is not None and old_conn != new_conn)

            if is_reconnected:
                # Сброс устаревшего кадра при переподключении / смене соединения
                self._previews.pop(serial, None)
                self._preview_sources.pop(serial, None)

            if serial in self._cards:
                card = self._cards[serial]
                card.set_custom_name(self._card_name(serial))
                card.update_device(dev)
                if is_reconnected:
                    card.clear_preview()
                    card.set_preview_source(None)
                elif not self._is_device_ready(dev):
                    # Убирай кадр при потере готовности
                    self._previews.pop(serial, None)
                    card.clear_preview()
                    card.set_preview_source(None)
                elif serial in self._previews:
                    # сохраняй кадр при обновлении того же снимка
                    card.set_photo(self._previews[serial])
                    if serial in self._preview_sources:
                        card.set_preview_source(self._preview_sources[serial])
            else:
                card = PreviewCard(
                    self._cards_container,
                    dev,
                    on_toggle=self._toggle_selection,
                    on_double_click=self._on_card_double_click,
                )
                self._cards[serial] = card
                self._bind_scroll(card)
                card.set_custom_name(self._card_name(serial))
                if self._is_device_ready(dev) and serial in self._previews:
                    card.set_photo(self._previews[serial])
                    if serial in self._preview_sources:
                        card.set_preview_source(self._preview_sources[serial])

            # сохраняй выбор
            card.set_selected(serial in self._selected_serials)

        for serial, card in self._cards.items():
            item = self._park_inventory.get(serial)
            hub_status = None
            if item is not None and item.hub_id is not None:
                hub_status = "stale" if item.hub_stale else "online" if item.hub_online else "offline"
            card.set_routes(
                has_usb=card.device.connection_type != "Hub",
                has_hub=hub_status is not None,
                hub_status=hub_status,
            )
            card.set_battery(item.battery if item is not None else None)

        self._active_connections = new_connections

        # 3. Применение фильтров, обновление списка и сетки
        self._update_badges()
        self._apply_filters()

    def set_preview_source(self, serial: str, source: str | None) -> None:
        """Устанавливает источник предпросмотра ('video'|'snapshot'|'pending'|None)."""
        self._preview_sources[serial] = source
        card = self._cards.get(serial)
        if card is not None:
            card.set_preview_source(source)

    def get_preview_source(self, serial: str) -> str | None:
        """Возвращает текущий установленный источник предпросмотра."""
        return self._preview_sources.get(serial)

    def _viewport_bounds(self) -> tuple[float, float, int]:
        if self._canvas.winfo_height() > 1:
            v_top = float(self._canvas.canvasy(0))
            v_bottom = float(self._canvas.canvasy(self._canvas.winfo_height()))
        else:
            v_top = float(self._canvas.canvasy(0))
            v_bottom = v_top + float(max(self._canvas.winfo_reqheight(), 470))

        if self._canvas.winfo_width() > 1:
            cols = max(1, self._columns)
        else:
            natural_w = max(self._canvas.winfo_reqwidth(), 700)
            cols = max(1, natural_w // CARD_SLOT_WIDTH, self._columns)

        return v_top, v_bottom, cols

    def preview_targets(self) -> list[DeviceInfo]:
        """Возвращает список готовых USB-устройств для обновления превью.

        Включает только готовые USB-устройства из текущего фильтра.
        Приоритет:
        1. Выбранные видимые готовые устройства (в стабильном порядке).
        2. Невыбранные готовые устройства, чьи карточки пересекают viewport холста.
        Не превышает MAX_CONCURRENT_DEVICES (20).
        Учитывает естественную геометрию до компоновки и при прокрутке.
        Помечает кэшированные кадры готовых нецелевых устройств как 'Пауза'.
        """
        if not self._visible_devices:
            return []

        bounds = self._viewport_bounds()
        selected_ready: list[DeviceInfo] = []
        viewport_unselected: list[DeviceInfo] = []
        ready_visible: list[DeviceInfo] = []

        for index, dev in enumerate(self._visible_devices):
            if not self._is_device_ready(dev):
                continue
            ready_visible.append(dev)
            if dev.serial in self._selected_serials:
                selected_ready.append(dev)
            elif self._card_intersects_viewport(dev.serial, index=index, bounds=bounds):
                viewport_unselected.append(dev)

        if not ready_visible:
            return []

        targets = (selected_ready + viewport_unselected)[:MAX_CONCURRENT_DEVICES]
        target_serials = {d.serial for d in targets}

        # Отмечаем как паузу кэшированные кадры готовых устройств, не попавших в targets
        for dev in ready_visible:
            if dev.serial not in target_serials:
                card = self._cards.get(dev.serial)
                if card is not None and card.has_frame:
                    if self._preview_sources.get(dev.serial) is not None:
                        self.set_preview_source(dev.serial, None)

        return targets

    def _card_intersects_viewport(
        self,
        serial: str,
        index: int | None = None,
        bounds: tuple[float, float, int] | None = None,
    ) -> bool:
        """Проверяет пересечение карточки устройства с областью видимости холста."""
        card = self._cards.get(serial)
        if card is None:
            return False

        if bounds is not None:
            v_top, v_bottom, cols = bounds
        else:
            v_top, v_bottom, cols = self._viewport_bounds()

        if index is None:
            for i, d in enumerate(self._visible_devices):
                if d.serial == serial:
                    index = i
                    break
            else:
                return False

        card_h = card.winfo_height()
        card_y = card.winfo_y()

        row = index // cols

        if card_h > 1 and (index == 0 or card_y > 0):
            card_top = float(card_y)
            card_bottom = card_top + float(card_h)
        else:
            natural_h = float(max(card.winfo_reqheight(), 350))
            card_top = 4.0 + row * (natural_h + 8.0)
            card_bottom = card_top + natural_h

        return card_bottom >= v_top and card_top <= v_bottom

    def set_preview(self, serial: str, png: bytes | None) -> None:
        """Устанавливает кадр предпросмотра для указанного serial.

        Принимает уже уменьшенный PNG или None при недоступности.
        Использует tk.PhotoImage без Pillow.
        Убирает кадр при потере готовности или исчезновении.
        """
        card = self._cards.get(serial)

        if png is None or len(png) == 0:
            self._previews.pop(serial, None)
            if card is not None:
                card.clear_preview()
            return

        # Проверка готовности устройства
        dev = self._devices_by_serial.get(serial)
        if dev is None or not self._is_device_ready(dev):
            self._previews.pop(serial, None)
            if card is not None:
                card.clear_preview()
            return

        try:
            try:
                photo = tk.PhotoImage(master=self, data=png, format="png")
            except Exception:
                photo = tk.PhotoImage(master=self, data=png)

            # Aspect fit: пропорциональное уменьшение, если кадр больше портретного места
            w = photo.width()
            h = photo.height()
            if w > 0 and h > 0 and (w > PREVIEW_WIDTH or h > PREVIEW_HEIGHT):
                scale = max((w + PREVIEW_WIDTH - 1) // PREVIEW_WIDTH, (h + PREVIEW_HEIGHT - 1) // PREVIEW_HEIGHT)
                if scale > 1:
                    photo = photo.subsample(scale, scale)
        except Exception:
            self._previews.pop(serial, None)
            if card is not None:
                card.clear_preview()
            return

        self._previews[serial] = photo
        if card is not None:
            card.set_photo(photo)

    def set_closeable_serials(self, serials: set[str]) -> None:
        """Принимает снимок активных и ожидающих сессий."""
        if serials != self._closeable_serials:
            self._closeable_serials = set(serials)
            self._update_close_button_state()

    def _visible_closeable_selection(self) -> list[str]:
        return [
            device.serial for device in self._visible_devices
            if device.serial in self._selected_serials and device.serial in self._closeable_serials
        ]

    def _update_close_button_state(self) -> None:
        can_close = self._close_devices is not None and bool(self._visible_closeable_selection())
        self._close_btn.state(["!disabled"] if can_close else ["disabled"])

    def selected_serials(self) -> list[str]:
        """Возвращает список серийных номеров выбранных USB-устройств."""
        if getattr(self, "retain_disconnected", False):
            return [s for s in self._devices_by_serial if s in self._selected_serials]
        return [d.serial for d in self._usb_devices if d.serial in self._selected_serials]

    def _toggle_selection(self, serial: str) -> None:
        """Переключает выбор устройства по серийному номеру."""
        if serial in self._selected_serials:
            self._selected_serials.remove(serial)
        else:
            self._selected_serials.add(serial)

        card = self._cards.get(serial)
        if card is not None:
            card.set_selected(serial in self._selected_serials)

        self._update_listbox()

    def visible_ready_selection(self) -> list[str]:
        """Возвращает выбранные устройства, доступные для действий в сетке."""
        return [
            d.serial for d in self._visible_devices
            if d.serial in self._selected_serials and self._is_device_ready(d)
        ]

    def _on_open_selected(self) -> None:
        """Открывает видимые готовые USB-цели и объясняет исключения."""
        if self._on_open_selection is None:
            self._open_devices(self.visible_ready_selection())
            return
        selected_devices = {
            serial: self._devices_by_serial[serial]
            for serial in self._selected_serials & self._devices_by_serial.keys()
        }
        plan = plan_screen_open(
            self._selected_serials,
            visible_ids=(device.serial for device in self._visible_devices),
            ready_usb_ids=self.visible_ready_selection(),
            state_by_id={
                serial: device.state.strip().lower() for serial, device in selected_devices.items()
            },
            names_by_id={
                serial: self._card_name(serial) or device.model or device.device_code or serial
                for serial, device in selected_devices.items()
            },
        )
        self._on_open_selection(list(plan.serials), plan.feedback)

    def _on_close_selected(self) -> None:
        serials = self._visible_closeable_selection()
        if serials and self._close_devices is not None:
            self._close_devices(serials)

    def _on_close_return(self, _event: tk.Event) -> str:
        self._close_btn.invoke()
        return "break"

    def _proxy_targets(self) -> list[Any]:
        targets = []
        for device in self._visible_devices:
            if device.serial in self._selected_serials:
                try:
                    if is_valid_usb_device(device):
                        targets.append(device)
                except Exception:
                    pass
        return targets

    def _on_configure_proxy(self) -> None:
        targets = self._proxy_targets()
        if targets and self._configure_proxy is not None:
            self._configure_proxy(targets)

    def _on_card_double_click(self, serial: str) -> None:
        """Двойной клик открывает этот телефон (только если готов)."""
        card = self._cards.get(serial)
        dev = self._devices_by_serial.get(serial)
        is_ready = False
        if dev is not None:
            is_ready = self._is_device_ready(dev)
        elif card is not None:
            is_ready = getattr(card, "is_ready", False)

        if not is_ready:
            return

        if callable(getattr(self, "on_open_screen", None)):
            self.on_open_screen(serial)
        else:
            self._open_devices([serial])

    def _needs_attention(self, device: DeviceInfo) -> bool:
        if device.connection_type == "Hub":
            item = self._park_inventory[device.serial]
            return item.hub_stale or not item.hub_online
        return not self._is_device_ready(device)

    def _update_badges(self) -> None:
        ready_count = sum(self._is_device_ready(device) for device in self._devices_by_serial.values())
        attention_count = sum(self._needs_attention(device) for device in self._devices_by_serial.values())
        self._badge_ready.config(text=f"Готовы по USB: {ready_count}")
        self._badge_attention.config(text=f"Внимание: {attention_count}")

    def _on_group_combobox_selected(self, _event: tk.Event) -> None:
        chosen = self._group_var.get()
        if chosen == "Все устройства":
            self.deselect_all()
        else:
            self.select_group(chosen)

    def get_device(self, serial: str) -> DeviceRow | None:
        """Возвращает информацию об устройстве по его серийному номеру."""
        dev = self._devices_by_serial.get(serial)
        if dev is None:
            return None
        custom_name = self._card_name(serial)
        state_raw = getattr(dev, "state", "").lower()
        if state_raw in ("offline", "disconnected"):
            status = "Нет связи"
        elif getattr(dev, "is_ready", False):
            card = self._cards.get(serial)
            status = card.status if card is not None else "Готов · USB"
        elif state_raw == "unauthorized":
            status = "Требуется подтверждение"
        else:
            status = getattr(dev, "state_display", "Не готов")

        card = self._cards.get(serial)
        battery = getattr(card, "battery", getattr(dev, "battery", None))

        return DeviceRow(
            device_id=serial,
            name=custom_name,
            model=getattr(dev, "model_display", getattr(dev, "model", serial)),
            status=status,
            battery=battery,
            last_seen=getattr(dev, "last_seen", None),
        )

    def all_devices(self) -> list[DeviceRow]:
        """Возвращает список всех известных устройств в виде DeviceRow."""
        serials = list(self._devices_by_serial.keys())
        for k in getattr(self, "_known_devices_store", {}):
            if k not in self._devices_by_serial:
                serials.append(k)
        res = []
        for s in serials:
            d = self.get_device(s)
            if d is not None:
                res.append(d)
        return res

    def select_device(self, serial: str, selected: bool = True) -> None:
        """Программно отмечает или снимает отметку с устройства."""
        if selected:
            self._selected_serials.add(serial)
        else:
            self._selected_serials.discard(serial)
        if serial in self._cards:
            self._cards[serial].set_selected(selected)
        self._update_listbox()
        self._sync_cards_selection()
        self._update_selection_label()

    def select_all_visible(self) -> None:
        """Выбирает все текущие видимые готовые устройства."""
        self.select_visible()

    def selected_device_ids(self) -> list[str]:
        """Возвращает список серийных номеров всех отмеченных устройств."""
        return list(self._selected_serials)

    def visible_selected_device_ids(self) -> list[str]:
        """Возвращает список серийных номеров видимых отмеченных устройств."""
        vis_serials = {d.serial for d in self._visible_devices}
        return [s for s in self._selected_serials if s in vis_serials]

    def set_names(self, names: dict[str, str]) -> None:
        """Псевдоним для set_device_names для совместимости с ParkView."""
        self.set_device_names(names)

    def reload_groups(self) -> None:
        """Перезагружает сохранённые группы из хранилища."""
        if self._group_store is None:
            return
        try:
            self._groups = self._group_store.list_groups()
        except DeviceGroupError:
            self._groups = {}
        if hasattr(self, "_group_combobox"):
            vals = ["Все устройства"] + list(self._groups.keys())
            self._group_combobox["values"] = vals
            if self._group_var.get() not in vals:
                self._group_var.set("Все устройства")
        if hasattr(self, "_group_panel"):
            if hasattr(self._group_panel, "_refresh"):
                self._group_panel._refresh()
            elif hasattr(self._group_panel, "reload"):
                self._group_panel.reload()


    def get_groups(self) -> dict[str, tuple[str, ...]]:
        """Возвращает словарь всех групп и их состава."""
        if self._group_store is not None:
            try:
                return self._group_store.list_groups()
            except DeviceGroupError:
                pass
        return dict(self._groups)

    def open_group_manager(self) -> GroupManagerDialog | None:
        """Открывает диалог управления группами."""
        if self._group_store is None:
            return None
        dlg = GroupManagerDialog(self)
        return dlg

    def create_group_from_selected(self, name: str) -> None:
        """Создаёт группу из текущих выбранных устройств."""
        if self._group_store is not None:
            self._group_store.create(name, list(self._selected_serials))
            self.reload_groups()

    def run_script_for_selected(self) -> None:
        """Запускает скрипт для выбранных готовых целей, передавая исключённые."""
        if self.on_run_script is not None:
            ready, excluded = self.get_launch_targets_and_excluded()
            self.on_run_script(ready, excluded=excluded)

    def get_launch_targets_and_excluded(self) -> tuple[list[str], list[dict[str, str]]]:
        """Формирует готовые цели и исключённые телефоны с причинами."""
        ready_targets: list[str] = []
        excluded_targets: list[dict[str, str]] = []

        for s in self._selected_serials:
            dev = self._devices_by_serial.get(s)
            if dev is not None and getattr(dev, "is_ready", False):
                ready_targets.append(s)
            else:
                reason = "Офлайн (нет связи)"
                if dev is not None:
                    state_raw = getattr(dev, "state", "").lower()
                    if state_raw == "unauthorized":
                        reason = "Требуется подтверждение RSA на телефоне"
                    elif state_raw in ("offline", "disconnected"):
                        reason = "Устройство офлайн (нет связи)"
                excluded_targets.append({"device_id": s, "reason": reason})

        self._last_excluded_targets = excluded_targets
        return ready_targets, excluded_targets

    def get_last_excluded_targets(self) -> list[dict[str, str]]:
        return list(self._last_excluded_targets)

    def inventory_usb_rows(self, devices: list[DeviceInfo]) -> list[DeviceInfo]:
        """Сохраняет известные USB-цели в инвентаре после отключения."""
        if not self.retain_disconnected:
            return devices
        connected = {device.serial for device in devices}
        return [
            *devices,
            *(replace(device, state="offline", is_ready=False)
              for serial, device in self._known_devices_store.items() if serial not in connected),
        ]

    def _card_name(self, serial: str) -> str | None:
        item = self._park_inventory.get(serial)
        return self._device_names.get(serial) or (item.name or None if item else None)

    def inventory_device(self, serial: str) -> ParkDevice | None:
        return self._park_inventory.get(serial)

    @staticmethod
    def _hub_state(item: ParkDevice) -> str:
        if item.hub_stale:
            return "Hub · Данные устарели"
        return "Hub · Онлайн" if item.hub_online else "Hub · Нет связи"

    def set_inventory(self, inventory: list[ParkDevice], devices: list[DeviceInfo]) -> None:
        """Отображает физические USB и отдельные карточки Hub в одной сетке."""
        self._park_inventory = {item.usb_serial or item.key: item for item in inventory}
        self.set_devices(devices)

    update_devices = set_devices

    def _on_listbox_space(self, event: tk.Event | None = None) -> str:
        sel = self._listbox.curselection()
        idx = sel[0] if sel else self._listbox.index(tk.ACTIVE)
        if 0 <= idx < len(self._visible_devices):
            self._toggle_selection(self._visible_devices[idx].serial)
        return "break"

    def _on_listbox_return(self, event: tk.Event | None = None) -> str:
        sel = self._listbox.curselection()
        idx = sel[0] if sel else self._listbox.index(tk.ACTIVE)
        if 0 <= idx < len(self._visible_devices):
            dev = self._visible_devices[idx]
            if self._is_device_ready(dev):
                self._open_devices([dev.serial])
        return "break"

    def _on_listbox_click(self, event: tk.Event) -> None:
        idx = self._listbox.nearest(event.y)
        bbox = self._listbox.bbox(idx)
        if bbox and bbox[1] <= event.y <= bbox[1] + bbox[3]:
            if 0 <= idx < len(self._visible_devices):
                self._toggle_selection(self._visible_devices[idx].serial)

    def _unavailable_row_label(self, dev: DeviceInfo) -> str:
        state_raw = getattr(dev, "state", "").lower()
        if state_raw == "hub_only":
            item = self._park_inventory.get(dev.serial)
            if item is not None:
                return self._hub_state(item)
            return getattr(dev, "state_display", "") or "Hub"
        if state_raw in ("offline", "disconnected"):
            return "Нет связи"
        if state_raw == "unauthorized":
            return "Нет допуска"
        state_display = getattr(dev, "state_display", "") or "Не готов"
        return state_display.split(" (", 1)[0]

    def _update_listbox(self, previous: Sequence[DeviceInfo] | None = None) -> None:
        if previous is None:
            previous = self._visible_devices

        rows: list[tuple[str, str, str, str]] = []
        for dev in self._visible_devices:
            is_checked = dev.serial in self._selected_serials
            is_ready = self._is_device_ready(dev)
            mark = "✓" if is_checked else "□"
            custom_name = self._card_name(dev.serial)
            if custom_name:
                name_display = f"{custom_name} ({dev.model_display})" if dev.model_display else custom_name
            else:
                name_display = dev.model_display
            if is_ready:
                text = f"  {mark}   {name_display}"
            else:
                text = f"  {mark}   {name_display} · {self._unavailable_row_label(dev)}"
            if is_checked:
                fg = theme.ACCENT
                bg = theme.SELECTED
            elif is_ready:
                fg = theme.TEXT
                bg = theme.RECESS
            else:
                fg = theme.MUTED
                bg = theme.RECESS
            rows.append((dev.serial, text, fg, bg))

        snapshot = tuple(rows)
        if snapshot != self._listbox_snapshot:
            self._listbox_snapshot = snapshot
            cur_sel = self._listbox.curselection()
            active_idx = self._listbox.index(tk.ACTIVE)
            selected = previous[cur_sel[0]].serial if cur_sel and cur_sel[0] < len(previous) else None
            active = previous[active_idx].serial if active_idx < len(previous) else None

            start, _ = self._listbox.yview()
            self._listbox.delete(0, tk.END)
            for index, (serial, text, fg, bg) in enumerate(rows):
                self._listbox.insert(tk.END, text)
                checked = serial in self._selected_serials
                self._listbox.itemconfigure(
                    index, foreground=fg, background=bg,
                    selectforeground=fg, selectbackground=bg if checked else "#1E293B",
                )
                if serial == selected:
                    self._listbox.selection_set(index)
                if serial == active:
                    self._listbox.activate(index)
            if previous == self._visible_devices:
                self._listbox.yview_moveto(start)

        self._selection_label.configure(text=f"Выбрано: {len(self._selected_serials)}")
        can_open = (
            bool(self._selected_serials) if self._on_open_selection is not None
            else bool(self.visible_ready_selection())
        )
        self._open_btn.state(["!disabled"] if can_open else ["disabled"])
        self._update_close_button_state()
        if self._configure_proxy is not None:
            self._proxy_btn.state(["!disabled"] if self._proxy_targets() else ["disabled"])

    def _relayout_cards(self) -> None:
        cols = max(1, self._columns)
        visible_order = tuple(d.serial for d in self._visible_devices)
        signature = (visible_order, cols, bool(self._devices_by_serial))
        if signature == self._layout_signature:
            return
        self._layout_signature = signature

        visible_serials = set(visible_order)
        for serial, card in self._cards.items():
            if serial not in visible_serials:
                card.grid_forget()

        if not self._visible_devices:
            if not self._devices_by_serial:
                self._empty_label.config(text="Нет подключенных USB-устройств")
                self._empty_hint.config(text="Подключите телефон по USB и разрешите отладку на его экране.")
            else:
                self._empty_label.config(text="Нет устройств, соответствующих фильтру")
                self._empty_hint.config(text="Измените поисковый запрос или выберите другой статус.")
            self._empty_state.place(relx=0.5, rely=0.43, anchor="center")
            return

        self._empty_state.place_forget()

        for i, dev in enumerate(self._visible_devices):
            card = self._cards.get(dev.serial)
            if card is not None:
                row = i // cols
                col = i % cols
                card.grid(row=row, column=col, padx=4, pady=4, sticky="n")
