"""Карточка USB-телефона и отрисовка его кадра."""

from __future__ import annotations

import tkinter as tk
from tkinter import font as tkfont, ttk
from typing import Callable

from desktop import theme
from desktop.adb_client import DeviceInfo
from desktop.park_card_header import ParkCardHeader, _truncate_text

UNAUTHORIZED_INSTRUCTION: str = "Разблокируйте устройство и разрешите отладку по USB"

PREVIEW_WIDTH = 148

PREVIEW_HEIGHT = 296

CARD_SLOT_WIDTH = 172


class PreviewCard(ttk.Frame):
    """Карточка отдельного USB-устройства с экраном предварительного просмотра."""

    _SELECTED_SURFACE = "#292E38"

    def __init__(
        self,
        master: tk.Misc,
        device: DeviceInfo,
        *,
        on_toggle: Callable[[str], None],
        on_double_click: Callable[[str], None],
        on_focus: Callable[[str], None] | None = None,
    ) -> None:
        super().__init__(master, style="Card.TFrame", padding=7)
        self._logical_bg = theme.CARD_BG
        self._logical_border = theme.BORDER_SUBTLE
        self._device = device
        self._on_toggle = on_toggle
        self._on_double_click = on_double_click
        self._on_focus = on_focus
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
        if battery is None:
            self._battery_label.configure(text="", fg=theme.MUTED)
        else:
            color = theme.DANGER if battery <= 15 else (theme.WARNING if battery <= 30 else theme.MUTED)
            self._battery_label.configure(text=f"{battery}%", fg=color)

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
        self._title_row = tk.Frame(self, bg=theme.CARD_BG)
        self._title_row.pack(fill=tk.X, padx=2, pady=(2, 4))

        self._labels_muted = not self._device.is_ready
        self._name_font = tkfont.Font(root=self, font=theme.BOLD_FONT)
        self._name_label = tk.Label(
            self._title_row,
            text=self._device.model_display,
            font=self._name_font,
            fg=theme.MUTED if self._labels_muted else theme.TEXT,
            bg=theme.CARD_BG,
            anchor="w",
        )
        self._battery_label = tk.Label(
            self._title_row, font=theme.SMALL_FONT, fg=theme.MUTED, bg=theme.CARD_BG,
        )
        self._battery_label.pack(side=tk.RIGHT, padx=(4, 0))
        self._name_label.pack(side=tk.LEFT, fill=tk.X, expand=True)
        self._name_label.bind("<Configure>", self._update_title)
        self._title_row.configure(height=self._name_label.winfo_reqheight())
        self._title_row.pack_propagate(False)

        self._header = ParkCardHeader(
            self,
            on_toggle=self._on_check_clicked,
            bg=theme.CARD_BG,
            text_color=theme.TEXT,
            muted_color=theme.MUTED,
            usb_color=theme.TEXT,
            hub_color=theme.ACCENT,
            border_color=theme.BORDER,
        )
        self._header.pack(fill=tk.X, padx=2, pady=(0, 4))
        self._update_header()

        # Портретная область кадра сохраняет пропорции экрана телефона.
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

    def _bind_events(self) -> None:
        # Двойной клик и одиночный фокус по любому элементу карточки (кроме чекбокса)
        for w in (
            self,
            self._header,
            self._header.status_label,
            self._preview_frame,
            self._preview_label,
            self._title_row,
            self._name_label,
            self._battery_label,
        ):
            w.bind("<Button-1>", self._on_card_click, add="+")
            w.bind("<Double-Button-1>", lambda e: self._on_double_click(self.serial))
            w.config(cursor="hand2")

        # Hover highlight for modern tactile feel
        self.bind("<Enter>", self._on_mouse_enter, add="+")
        self.bind("<Leave>", self._on_mouse_leave, add="+")

    def _on_card_click(self, _event: tk.Event) -> None:
        if self._on_focus is not None:
            self._on_focus(self.serial)

    def cget(self, key: str):
        if key in ("bg", "background"):
            return self._logical_bg
        if key == "highlightbackground":
            return self._logical_border
        return super().cget(key)

    def _on_mouse_enter(self, _event: tk.Event) -> None:
        if not self._is_selected:
            self._logical_border = theme.BORDER
            self.configure(style="Hover.Card.TFrame")

    def _on_mouse_leave(self, _event: tk.Event) -> None:
        if not self._is_selected:
            self._logical_border = theme.BORDER_SUBTLE
            self.configure(style="Card.TFrame")

    def _on_check_clicked(self) -> None:
        self._on_toggle(self.serial)

    def set_selected(self, selected: bool) -> None:
        """Переключает визуальное выделение карточки."""
        if self._is_selected == selected:
            return
        self._is_selected = selected
        self._logical_bg = theme.SELECTED if selected else theme.CARD_BG
        self._logical_border = theme.ACCENT if selected else theme.BORDER_SUBTLE
        visual_bg = self._SELECTED_SURFACE if selected else theme.CARD_BG
        self.configure(style="Selected.Card.TFrame" if selected else "Card.TFrame")
        self._title_row.config(bg=visual_bg)
        self._name_label.config(bg=visual_bg)
        self._battery_label.config(bg=visual_bg)
        self._header.set_bg(visual_bg)
        self._update_header()

    def set_custom_name(self, name: str | None) -> None:
        """Устанавливает или очищает пользовательское имя устройства с сервера."""
        normalized = name.strip() if name and name.strip() else None
        if normalized == self._custom_name:
            return
        self._custom_name = normalized
        self._update_title()

    def _update_title(self, _event: tk.Event | None = None) -> None:
        title = self._custom_name or self._device.model_display
        width = self._name_label.winfo_width()
        if width > 1:
            title = _truncate_text(title, self._name_font, width - 4)
        if title != self._name_label.cget("text"):
            self._name_label.configure(text=title)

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
        previous_model = self._device.model_display
        self._device = device
        if self._custom_name is None and previous_model != device.model_display:
            self._update_title()
        muted = not device.is_ready
        if muted != self._labels_muted:
            self._labels_muted = muted
            self._name_label.config(fg=theme.MUTED if muted else theme.TEXT)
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
                "online": ("● Онлайн", theme.SUCCESS),
                "stale": ("● Устарело", theme.WARNING),
            }.get(self._hub_status, ("● Нет связи", theme.MUTED))
        elif state_raw in ("offline", "disconnected"):
            state, color = "● Нет связи", theme.MUTED
        elif device.is_ready:
            preview_status, color = self._preview_status()
            if preview_status:
                state = f"● {preview_status}"
                if preview_status in ("Видео", "Снимок"):
                    color = theme.ACCENT if self._is_selected else theme.SUCCESS
            else:
                state = "● Готов"
                color = theme.ACCENT if self._is_selected else theme.SUCCESS
        elif state_raw == "unauthorized":
            state, color = "● Нет допуска", theme.WARNING
        else:
            state_text = device.state_display or "Не готов"
            state, color = f"● {state_text.split(' (', 1)[0]}", theme.MUTED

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
