"""Правый плавающий инспектор одного телефона (PhoneCardView) для вкладки «Парк»."""

from __future__ import annotations

import tkinter as tk
from tkinter import ttk
from typing import Any, Callable, Mapping

from desktop import theme


class PhoneCardView(ttk.Frame):
    """Детальная карточка выбранного телефона в правом плавающем инспекторе."""

    def __init__(
        self,
        parent: tk.Misc,
        *,
        on_check: Callable[[str], None] | None = None,
        on_open_screen: Callable[[str], None] | None = None,
        on_diagnostics: Callable[[str], None] | None = None,
        on_rename: Callable[[str], None] | None = None,
        on_network: Callable[[str], None] | None = None,
        **kwargs: Any,
    ) -> None:
        kwargs.setdefault("style", "Surface.TFrame")
        super().__init__(parent, **kwargs)
        self.on_check = on_check
        self.on_open_screen = on_open_screen
        self.on_diagnostics = on_diagnostics
        self.on_rename = on_rename
        self.on_network = on_network

        self._snapshot: dict[str, Any] | None = None

        self._create_widgets()
        self._bind_keys()
        self._render_view()

    def _create_widgets(self) -> None:
        self._card = ttk.Frame(self, style="Surface.TFrame")
        self._card.pack(fill=tk.BOTH, expand=True)

        self._empty_frame = ttk.Frame(self._card, style="Surface.TFrame")
        self._empty_label = ttk.Label(
            self._empty_frame,
            text="Выберите телефон в сетке",
            style="Status.Surface.TLabel",
            justify=tk.CENTER,
        )
        self._empty_label.place(relx=0.5, rely=0.45, anchor="center")

        self._content_frame = ttk.Frame(self._card, style="Surface.TFrame")

        # Шапка: имя, кнопка «Имя…», статус-пилюля
        title_line = ttk.Frame(self._content_frame, style="Surface.TFrame")
        title_line.pack(fill=tk.X, pady=(0, 4))

        self._lbl_name = ttk.Label(
            title_line,
            text="",
            style="Title.Surface.TLabel",
        )
        self._lbl_name.configure(wraplength=150)

        self._lbl_busy = ttk.Label(
            title_line,
            text="",
            style="Success.Badge.TLabel",
        )
        self._lbl_busy.pack(side=tk.RIGHT, padx=(6, 0))

        self._btn_rename = ttk.Button(
            title_line,
            text="Имя…",
            style="Surface.Quiet.TButton",
            command=self._handle_rename,
        )
        self._btn_rename.pack(side=tk.RIGHT)
        self._lbl_name.pack(side=tk.LEFT, fill=tk.X, expand=True)

        # Подзаголовок: модель и серийный номер
        self._lbl_device_info = ttk.Label(
            self._content_frame,
            text="",
            style="Status.Surface.TLabel",
            wraplength=240,
        )
        self._lbl_device_info.pack(anchor=tk.W, pady=(0, 10))

        tk.Frame(self._content_frame, height=1, bg=theme.BORDER_SUBTLE).pack(fill=tk.X, pady=(0, 10))

        # 2-колоночная сетка метаданных
        meta_grid = ttk.Frame(self._content_frame, style="Surface.TFrame")
        meta_grid.pack(fill=tk.X, pady=(0, 8))
        meta_grid.columnconfigure(0, minsize=82)
        meta_grid.columnconfigure(1, weight=1)

        def add_meta_row(row: int, label: str) -> ttk.Label:
            ttk.Label(meta_grid, text=label, style="Status.Surface.TLabel", anchor=tk.W).grid(
                row=row, column=0, sticky="nw", pady=3, padx=(0, 8),
            )
            val = ttk.Label(meta_grid, text="", style="Surface.TLabel", anchor=tk.W)
            val.grid(row=row, column=1, sticky="ew", pady=3)
            return val

        self._lbl_groups = add_meta_row(0, "Группы")
        self._lbl_usb_state = add_meta_row(1, "USB")
        self._lbl_hub_state = add_meta_row(2, "Hub")
        self._lbl_battery = add_meta_row(3, "Заряд")
        self._lbl_tools = add_meta_row(4, "Инструменты")
        self._lbl_last_seen = add_meta_row(5, "Наблюдение")
        self._last_seen_key_label = meta_grid.grid_slaves(row=5, column=0)[0]

        # Блок причины недоступности (показывается только при наличии проблемы)
        self._reason_frame = ttk.Frame(self._content_frame, style="Alert.Warning.TFrame", padding=(10, 8))
        self._lbl_reason = tk.Label(
            self._reason_frame,
            text="",
            font=theme.SMALL_FONT,
            fg=theme.WARNING,
            bg=theme.WARNING_BG,
            wraplength=220,
            justify=tk.LEFT,
            anchor="w",
        )
        self._lbl_reason.pack(fill=tk.X)

        # Нижняя панель действий на всю ширину
        self._actions_frame = ttk.Frame(self._content_frame, style="Surface.TFrame")
        self._actions_frame.pack(fill=tk.X, side=tk.BOTTOM, pady=(10, 0))

        self._btn_screen = ttk.Button(
            self._actions_frame,
            text="Открыть экран",
            style="Surface.Primary.TButton",
            command=self._handle_open_screen,
        )
        self._btn_screen.pack(fill=tk.X, pady=(0, 6))

        mid_row = ttk.Frame(self._actions_frame, style="Surface.TFrame")
        mid_row.pack(fill=tk.X, pady=(0, 6))
        mid_row.columnconfigure(0, weight=1, uniform="act")
        mid_row.columnconfigure(1, weight=1, uniform="act")

        self._btn_check = ttk.Button(
            mid_row,
            text="Проверить",
            style="Surface.TButton",
            command=self._handle_check,
        )
        self._btn_check.grid(row=0, column=0, sticky="ew", padx=(0, 4))

        self._btn_network = ttk.Button(
            mid_row,
            text="Сеть…",
            style="Surface.TButton",
            command=self._handle_network,
        )
        if self.on_network is not None:
            self._btn_network.grid(row=0, column=1, sticky="ew", padx=(4, 0))
        else:
            self._btn_check.grid(row=0, column=0, columnspan=2, sticky="ew")

        self._btn_diag = ttk.Button(
            self._actions_frame,
            text="Экспорт отчёта…",
            style="Surface.Quiet.TButton",
            command=self._handle_diagnostics,
        )
        self._btn_diag.pack(fill=tk.X)

        self.bind("<Configure>", self._on_configure)

    def _bind_keys(self) -> None:
        self.bind("<Key-c>", lambda _: self._handle_check())
        self.bind("<Key-C>", lambda _: self._handle_check())
        self.bind("<Key-s>", lambda _: self._handle_open_screen())
        self.bind("<Key-S>", lambda _: self._handle_open_screen())
        self.bind("<Key-d>", lambda _: self._handle_diagnostics())
        self.bind("<Key-D>", lambda _: self._handle_diagnostics())
        self.bind("<Key-r>", lambda _: self._handle_rename())
        self.bind("<Key-R>", lambda _: self._handle_rename())

    def _on_configure(self, event: tk.Event) -> None:
        wrap_width = max(140, event.width - 36)
        self._lbl_reason.configure(wraplength=wrap_width)
        self._lbl_device_info.configure(wraplength=wrap_width)
        meta_wrap = max(100, wrap_width - 82)
        self._lbl_groups.configure(wraplength=meta_wrap)
        self._lbl_tools.configure(wraplength=meta_wrap)

    def _get_target_id(self) -> str | None:
        if not self._snapshot:
            return None
        return str(self._snapshot.get("device_id", ""))

    def _handle_check(self) -> None:
        dev_id = self._get_target_id()
        if dev_id and self.is_check_enabled() and self.on_check:
            self.on_check(dev_id)

    def _handle_open_screen(self) -> None:
        dev_id = self._get_target_id()
        if dev_id and self.is_open_screen_enabled() and self.on_open_screen:
            self.on_open_screen(dev_id)

    def _handle_diagnostics(self) -> None:
        dev_id = self._get_target_id()
        if dev_id and self.on_diagnostics:
            self.on_diagnostics(dev_id)

    def _handle_network(self) -> None:
        target = self._get_target_id()
        if target is not None and self.on_network is not None:
            self.on_network(target)

    def _handle_rename(self) -> None:
        dev_id = self._get_target_id()
        if dev_id and self.on_rename:
            self.on_rename(dev_id)

    def _render_view(self) -> None:
        if self._snapshot is None:
            self._content_frame.pack_forget()
            self._empty_frame.pack(fill=tk.BOTH, expand=True)
            return

        self._empty_frame.pack_forget()
        self._content_frame.pack(fill=tk.BOTH, expand=True)

        snap = self._snapshot
        device_id = str(snap.get("device_id", ""))
        name = snap.get("name") or device_id
        model = snap.get("model") or ""
        groups = snap.get("groups") or []
        last_seen = snap.get("last_seen")
        usb_state = snap.get("usb_state") or "не подключён"
        hub_state = snap.get("hub_state") or "не привязан"
        battery = snap.get("battery")
        battery_stale = snap.get("battery_stale") is True
        busy = snap.get("busy") is True
        can_check = snap.get("can_check") is True
        can_open_screen = snap.get("can_open_screen") is True
        reason = snap.get("reason")

        self._lbl_name.configure(text=str(name))
        info_str = f"{model} · {device_id}" if model else device_id
        self._lbl_device_info.configure(text=info_str)

        groups_str = ", ".join(str(g) for g in groups) if groups else "Без группы"
        self._lbl_groups.configure(text=groups_str, style="Surface.TLabel" if groups else "Status.Surface.TLabel")

        if busy:
            self._lbl_busy.configure(text="Занят", style="Warning.Badge.TLabel")
        else:
            self._lbl_busy.configure(text="Свободен", style="Success.Badge.TLabel")

        self._lbl_usb_state.configure(
            text=str(usb_state),
            style=self._get_route_style(str(usb_state)),
        )
        self._lbl_hub_state.configure(
            text=str(hub_state),
            style=self._get_route_style(str(hub_state)),
        )
        tools = []
        for key, tool_name in (("adb_available", "ADB"), ("scrcpy_available", "scrcpy")):
            if key in snap:
                tools.append(f"{tool_name} {'найден' if snap[key] else 'не найден'}")
        self._lbl_tools.configure(text=" · ".join(tools) if tools else "—", style="Status.Surface.TLabel")

        if battery is None:
            bat_text = "—"
            bat_style = "Status.Surface.TLabel"
        elif battery_stale:
            bat_text = f"{battery}% · старые данные"
            bat_style = "Warning.Surface.TLabel"
        else:
            bat_text = f"{battery}%"
            bat_style = "Success.Surface.TLabel" if battery >= 20 else "Danger.Surface.TLabel"
        self._lbl_battery.configure(text=bat_text, style=bat_style)

        if last_seen:
            self._lbl_last_seen.configure(text=str(last_seen))
            self._last_seen_key_label.grid()
            self._lbl_last_seen.grid()
        else:
            self._last_seen_key_label.grid_remove()
            self._lbl_last_seen.grid_remove()

        if reason:
            self._reason_frame.pack(fill=tk.X, pady=(6, 4))
            self._lbl_reason.configure(text=str(reason))
        else:
            self._reason_frame.pack_forget()
            self._lbl_reason.configure(text="")

        self._btn_check.configure(state="normal" if can_check else "disabled")
        if self.on_network is not None:
            self._btn_network.configure(state="normal" if snap.get("can_configure_network") else "disabled")
        self._btn_screen.configure(state="normal" if can_open_screen else "disabled")

    @staticmethod
    def _get_route_style(state_str: str) -> str:
        s = state_str.lower()
        if any(err in s for err in ("отключ", "нет связи", "офлайн", "offline", "недоступен")):
            return "Danger.Surface.TLabel"
        if any(warning in s for warning in (
            "авторизац", "unauthorized", "старые данные", "не подтверждён", "неоднозначная",
        )):
            return "Warning.Surface.TLabel"
        if any(ok in s for ok in ("готов", "подключён", "онлайн", "online")):
            return "Success.Surface.TLabel"
        return "Status.Surface.TLabel"

    def set_phone(self, snapshot: Mapping[str, Any] | None) -> None:
        self._snapshot = None if snapshot is None else dict(snapshot)
        self._render_view()

    def get_phone(self) -> dict[str, Any] | None:
        return None if self._snapshot is None else dict(self._snapshot)

    def get_device_id(self) -> str | None:
        return self._get_target_id()

    def get_battery_text(self) -> str:
        return self._lbl_battery.cget("text")

    def get_usb_text(self) -> str:
        return self._lbl_usb_state.cget("text")

    def get_hub_text(self) -> str:
        return self._lbl_hub_state.cget("text")

    def get_reason_text(self) -> str:
        if self._reason_frame.winfo_manager() != "pack":
            return ""
        return self._lbl_reason.cget("text")

    def is_empty_state_visible(self) -> bool:
        return self._empty_frame.winfo_manager() == "pack"

    def is_check_enabled(self) -> bool:
        return str(self._btn_check.cget("state")) == "normal"

    def is_open_screen_enabled(self) -> bool:
        return str(self._btn_screen.cget("state")) == "normal"

    def trigger_check(self) -> bool:
        if self.is_check_enabled():
            self._handle_check()
            return True
        return False

    def trigger_open_screen(self) -> bool:
        if self.is_open_screen_enabled():
            self._handle_open_screen()
            return True
        return False

    def trigger_diagnostics(self) -> bool:
        dev_id = self._get_target_id()
        if dev_id:
            self._handle_diagnostics()
            return True
        return False

    def trigger_rename(self) -> bool:
        dev_id = self._get_target_id()
        if dev_id:
            self._handle_rename()
            return True
        return False
