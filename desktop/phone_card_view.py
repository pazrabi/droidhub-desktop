"""Компактная карточка одного телефона (PhoneCardView) для вкладки «Парк».

Реализована на базе Tkinter/ttk в теме DroidHub в соответствии со стратегией
docs/desktop-strategy.md. Показывает состояние выбранного телефона:
- раздельное отображение маршрутов USB и Hub;
- заряд батареи (прочерк при отсутствии, пометка «старые данные» при battery_stale);
- причину недоступности проверки или экрана;
- кнопки «Диагностика» и «Экран» с учётом can_check и can_open_screen;
- кнопку «Отчёт» и переименование;
- пустое состояние «Выберите телефон в Парке» при set_phone(None);
- адаптацию под компактную ширину и клавиатурные команды.
"""

from __future__ import annotations

import tkinter as tk
from tkinter import ttk
from typing import Any, Callable, Mapping

from desktop import theme


class PhoneCardView(ttk.Frame):
    """Виджет детальной компактной карточки выбранного телефона.

    Контракт:
        PhoneCardView(parent, *, on_check, on_open_screen, on_diagnostics, on_rename)
        set_phone(snapshot: Mapping[str, Any] | None)
    """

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

    # -------------------------------------------------------------------------
    # Построение интерфейса
    # -------------------------------------------------------------------------

    def _create_widgets(self) -> None:
        self._card = ttk.Frame(self, padding=(8, 7))
        self._card.pack(fill=tk.BOTH, expand=True)
        ttk.Label(self._card, text="Карточка телефона", style="Header.TLabel").pack(anchor=tk.W, pady=(0, 4))

        self._empty_label = ttk.Label(
            self._card, text="Выберите телефон в Парке", style="Status.TLabel",
        )

        # 2. Рабочее содержимое карточки
        self._content_frame = ttk.Frame(self._card)

        # Заголовочная строка: Имя, модель и кнопка переименования
        title_line = ttk.Frame(self._content_frame)
        title_line.pack(fill=tk.X, pady=(0, 4))

        self._lbl_name = ttk.Label(
            title_line,
            text="",
            font=theme.BOLD_FONT,
            style="Header.TLabel",
        )
        self._lbl_name.configure(wraplength=190)

        self._btn_rename = ttk.Button(
            title_line,
            text="Имя…",
            style="Compact.TButton",
            command=self._handle_rename,
        )
        self._btn_rename.pack(side=tk.RIGHT)
        self._lbl_name.pack(side=tk.LEFT, fill=tk.X, expand=True)

        # Вторая строка: Модель и Device ID
        self._lbl_device_info = ttk.Label(
            self._content_frame,
            text="",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
            wraplength=270,
        )
        self._lbl_device_info.pack(anchor=tk.W, pady=(0, 4))

        # Группы и последнее наблюдение
        meta_line = ttk.Frame(self._content_frame)
        meta_line.pack(fill=tk.X, pady=(0, 4))

        self._lbl_groups = ttk.Label(
            meta_line,
            text="",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
        )
        self._lbl_groups.pack(side=tk.LEFT)

        self._lbl_busy = ttk.Label(
            meta_line,
            text="",
            font=theme.BADGE_FONT,
            style="Badge.TLabel",
        )
        self._lbl_busy.pack(side=tk.RIGHT)

        # Разделитель
        sep1 = tk.Frame(self._content_frame, height=1, bg=theme.BORDER_SUBTLE)
        sep1.pack(fill=tk.X, pady=(0, 4))

        # Блок маршрутов: USB и Hub раздельно
        routes_box = ttk.Frame(self._content_frame)
        routes_box.pack(fill=tk.X, pady=(0, 3))

        # Маршрут USB
        usb_line = ttk.Frame(routes_box)
        usb_line.pack(fill=tk.X, pady=1)

        lbl_usb_prefix = ttk.Label(
            usb_line,
            text="USB:",
            font=theme.BOLD_FONT,
            width=5,
            anchor=tk.W,
        )
        lbl_usb_prefix.pack(side=tk.LEFT)

        self._lbl_usb_state = ttk.Label(
            usb_line,
            text="",
            font=theme.SMALL_FONT,
        )
        self._lbl_usb_state.pack(side=tk.LEFT, fill=tk.X, expand=True)

        # Маршрут Hub
        hub_line = ttk.Frame(routes_box)
        hub_line.pack(fill=tk.X, pady=1)

        lbl_hub_prefix = ttk.Label(
            hub_line,
            text="Hub:",
            font=theme.BOLD_FONT,
            width=5,
            anchor=tk.W,
        )
        lbl_hub_prefix.pack(side=tk.LEFT)

        self._lbl_hub_state = ttk.Label(
            hub_line,
            text="",
            font=theme.SMALL_FONT,
        )
        self._lbl_hub_state.pack(side=tk.LEFT, fill=tk.X, expand=True)

        self._lbl_tools = ttk.Label(routes_box, style="Status.TLabel")
        self._lbl_tools.pack(anchor=tk.W, pady=1)

        # Заряд батареи
        battery_line = ttk.Frame(routes_box)
        battery_line.pack(fill=tk.X, pady=1)

        lbl_bat_prefix = ttk.Label(
            battery_line,
            text="Заряд:",
            font=theme.BOLD_FONT,
            width=5,
            anchor=tk.W,
        )
        lbl_bat_prefix.pack(side=tk.LEFT)

        self._lbl_battery = ttk.Label(
            battery_line,
            text="",
            font=theme.SMALL_FONT,
        )
        self._lbl_battery.pack(side=tk.LEFT, fill=tk.X, expand=True)

        # Блок последнего наблюдения (last_seen)
        self._lbl_last_seen = ttk.Label(
            routes_box,
            text="",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
        )
        self._lbl_last_seen.pack(anchor=tk.W, pady=(2, 0))

        # Разделитель
        sep2 = tk.Frame(self._content_frame, height=1, bg=theme.BORDER_SUBTLE)
        sep2.pack(fill=tk.X, pady=3)

        # Блок причины недоступности или ошибки
        self._reason_frame = ttk.Frame(self._content_frame, padding="6 4 6 4")
        self._lbl_reason = ttk.Label(
            self._reason_frame,
            text="",
            font=theme.SMALL_FONT,
            style="Warning.TLabel",
            wraplength=260,
            justify=tk.LEFT,
        )
        self._lbl_reason.pack(fill=tk.X)

        # Панель действий: Диагностика, Экран, Отчёт
        self._actions_frame = ttk.Frame(self._content_frame)
        self._actions_frame.pack(fill=tk.X, side=tk.BOTTOM, pady=(6, 0))

        self._btn_check = ttk.Button(
            self._actions_frame,
            text="Диагностика",
            style="Compact.TButton",
            command=self._handle_check,
        )
        self._btn_check.pack(side=tk.LEFT, padx=(0, 4), expand=True, fill=tk.X)

        self._btn_screen = ttk.Button(
            self._actions_frame,
            text="Экран",
            style="Compact.TButton",
            command=self._handle_open_screen,
        )
        self._btn_screen.pack(side=tk.LEFT, padx=(0, 4), expand=True, fill=tk.X)

        self._btn_diag = ttk.Button(
            self._actions_frame,
            text="Отчёт",
            style="Compact.TButton",
            command=self._handle_diagnostics,
        )
        self._btn_diag.pack(side=tk.LEFT, expand=True, fill=tk.X)

        if self.on_network is not None:
            self._btn_network = ttk.Button(
                self._content_frame, text="Сеть Android…", style="Compact.TButton",
                command=self._handle_network,
            )
            self._btn_network.pack(side=tk.BOTTOM, fill=tk.X, pady=(3, 0))

        self.bind("<Configure>", self._on_configure)

    def _bind_keys(self) -> None:
        """Привязывает клавиатурные команды для быстрого вызова действий."""
        self.bind("<Key-c>", lambda _: self._handle_check())
        self.bind("<Key-C>", lambda _: self._handle_check())
        self.bind("<Key-s>", lambda _: self._handle_open_screen())
        self.bind("<Key-S>", lambda _: self._handle_open_screen())
        self.bind("<Key-d>", lambda _: self._handle_diagnostics())
        self.bind("<Key-D>", lambda _: self._handle_diagnostics())
        self.bind("<Key-r>", lambda _: self._handle_rename())
        self.bind("<Key-R>", lambda _: self._handle_rename())

    def _on_configure(self, event: tk.Event) -> None:
        """Подстраивает wraplength текстовых меток под ширину виджета."""
        wrap_width = max(180, event.width - 40)
        self._lbl_reason.configure(wraplength=wrap_width)
        self._lbl_device_info.configure(wraplength=wrap_width)
        self._lbl_groups.configure(wraplength=wrap_width)

    # -------------------------------------------------------------------------
    # Обработчики действий
    # -------------------------------------------------------------------------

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

    # -------------------------------------------------------------------------
    # Отрисовка
    # -------------------------------------------------------------------------

    def _render_view(self) -> None:
        if self._snapshot is None:
            self._content_frame.pack_forget()
            self._empty_label.pack(anchor=tk.W, pady=(0, 3))
            return

        self._empty_label.pack_forget()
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

        # 1. Заголовок и модель
        self._lbl_name.configure(text=str(name))
        info_str = f"{model} · {device_id}" if model else device_id
        self._lbl_device_info.configure(text=info_str)

        # 2. Группы
        if groups:
            groups_str = f"Группы: {', '.join(str(g) for g in groups)}"
        else:
            groups_str = "Без группы"
        self._lbl_groups.configure(text=groups_str)

        # Статус занятости
        if busy:
            self._lbl_busy.configure(text="ЗАНЯТ", style="Warning.TLabel")
        else:
            self._lbl_busy.configure(text="СВОБОДЕН", style="Success.TLabel")

        # 3. Маршруты USB и Hub (раздельно)
        self._lbl_usb_state.configure(
            text=str(usb_state),
            style=self._get_route_style(str(usb_state)),
        )
        self._lbl_hub_state.configure(
            text=str(hub_state),
            style=self._get_route_style(str(hub_state)),
        )
        tools = []
        for key, name in (("adb_available", "ADB"), ("scrcpy_available", "scrcpy")):
            if key in snap:
                tools.append(f"{name} {'найден' if snap[key] else 'не найден'}")
        self._lbl_tools.configure(text=" · ".join(tools))

        # 4. Заряд батареи
        if battery is None:
            bat_text = "—"
            bat_style = "Status.TLabel"
        else:
            if battery_stale:
                bat_text = f"{battery}% · старые данные"
                bat_style = "Warning.TLabel"
            else:
                bat_text = f"{battery}%"
                bat_style = "Success.TLabel" if battery >= 20 else "Danger.TLabel"

        self._lbl_battery.configure(text=bat_text, style=bat_style)

        # 5. Время последнего наблюдения
        if last_seen:
            self._lbl_last_seen.configure(text=f"Наблюдение: {last_seen}")
            self._lbl_last_seen.pack(anchor=tk.W, pady=(2, 0))
        else:
            self._lbl_last_seen.pack_forget()

        # 6. Причина недоступности или предупреждение
        if reason:
            self._reason_frame.pack(fill=tk.X, pady=(4, 6))
            self._lbl_reason.configure(text=f"⚠ {reason}")
        else:
            self._reason_frame.pack_forget()
            self._lbl_reason.configure(text="")

        # 7. Доступность кнопок действий
        self._btn_check.configure(state="normal" if can_check else "disabled")

        if self.on_network is not None:
            self._btn_network.configure(state="normal" if snap.get("can_configure_network") else "disabled")

        if can_open_screen:
            self._btn_screen.configure(state="normal")
        else:
            self._btn_screen.configure(state="disabled")

    @staticmethod
    def _get_route_style(state_str: str) -> str:
        s = state_str.lower()
        if any(err in s for err in ("отключ", "нет связи", "офлайн", "offline", "недоступен")):
            return "Danger.TLabel"
        if any(warning in s for warning in (
            "авторизац", "unauthorized", "старые данные", "не подтверждён", "неоднозначная",
        )):
            return "Warning.TLabel"
        if any(ok in s for ok in ("готов", "подключён", "онлайн", "online")):
            return "Success.TLabel"
        return "Status.TLabel"

    # -------------------------------------------------------------------------
    # Публичный контракт
    # -------------------------------------------------------------------------

    def set_phone(self, snapshot: Mapping[str, Any] | None) -> None:
        """Принимает снимок выбранного телефона или None для сброса."""
        if snapshot is None:
            self._snapshot = None
        else:
            self._snapshot = dict(snapshot)

        self._render_view()

    def get_phone(self) -> dict[str, Any] | None:
        """Возвращает копию текущего снимка телефона."""
        if self._snapshot is None:
            return None
        return dict(self._snapshot)

    def get_device_id(self) -> str | None:
        """Возвращает device_id текущего телефона."""
        return self._get_target_id()

    def get_battery_text(self) -> str:
        """Возвращает отображаемый текст заряда батареи."""
        return self._lbl_battery.cget("text")

    def get_usb_text(self) -> str:
        """Возвращает отображаемый статус маршрута USB."""
        return self._lbl_usb_state.cget("text")

    def get_hub_text(self) -> str:
        """Возвращает отображаемый статус маршрута Hub."""
        return self._lbl_hub_state.cget("text")

    def get_reason_text(self) -> str:
        """Возвращает отображаемый текст причины недоступности."""
        if self._reason_frame.winfo_manager() != "pack":
            return ""
        return self._lbl_reason.cget("text")

    def is_empty_state_visible(self) -> bool:
        """True, если отображается пустое состояние («Выберите телефон в Парке»)."""
        return self._empty_label.winfo_manager() == "pack"

    def is_check_enabled(self) -> bool:
        """True, если кнопка «Диагностика» активна."""
        return str(self._btn_check.cget("state")) == "normal"

    def is_open_screen_enabled(self) -> bool:
        """True, если кнопка «Открыть экран» активна."""
        return str(self._btn_screen.cget("state")) == "normal"

    def trigger_check(self) -> bool:
        """Вызывает действие проверки, если разрешено."""
        if self.is_check_enabled():
            self._handle_check()
            return True
        return False

    def trigger_open_screen(self) -> bool:
        """Вызывает открытие экрана, если разрешено."""
        if self.is_open_screen_enabled():
            self._handle_open_screen()
            return True
        return False

    def trigger_diagnostics(self) -> bool:
        """Вызывает диагностику телефона."""
        dev_id = self._get_target_id()
        if dev_id:
            self._handle_diagnostics()
            return True
        return False

    def trigger_rename(self) -> bool:
        """Вызывает диалог переименования."""
        dev_id = self._get_target_id()
        if dev_id:
            self._handle_rename()
            return True
        return False


# -----------------------------------------------------------------------------
# Демонстрационный стенд
# -----------------------------------------------------------------------------

def _run_demo() -> None:
    """Запускает демонстрационный стенд карточки одного телефона."""
    root = tk.Tk()
    root.title("DroidHub Desktop · Карточка телефона (Демо)")
    root.geometry("340x480")
    theme.install(root)

    demo_phones = [
        None,
        {
            "device_id": "a877a2d0",
            "name": "Redmi Note 11",
            "model": "2201117TY",
            "groups": ["Стенд", "Пилот"],
            "last_seen": "13:24:09",
            "usb_state": "Готов · USB",
            "hub_state": "Привязан · Онлайн",
            "battery": 63,
            "battery_stale": False,
            "busy": False,
            "can_check": True,
            "can_open_screen": True,
            "reason": None,
        },
        {
            "device_id": "3113312030003332",
            "name": "Realme C30s",
            "model": "RMX3690",
            "groups": ["Стенд"],
            "last_seen": "13:25:12",
            "usb_state": "Отключён",
            "hub_state": "Не привязан",
            "battery": 86,
            "battery_stale": True,
            "busy": False,
            "can_check": False,
            "can_open_screen": False,
            "reason": "Кабель USB отключён. Подключите телефон для управления.",
        },
    ]
    idx = 1

    def on_check(dev_id: str) -> None:
        print(f"[Демо] Проверка готовности для: {dev_id}")

    def on_open_screen(dev_id: str) -> None:
        print(f"[Демо] Открытие экрана для: {dev_id}")

    def on_diagnostics(dev_id: str) -> None:
        print(f"[Демо] Диагностика для: {dev_id}")

    def on_rename(dev_id: str) -> None:
        print(f"[Демо] Переименование для: {dev_id}")

    view = PhoneCardView(
        root,
        on_check=on_check,
        on_open_screen=on_open_screen,
        on_diagnostics=on_diagnostics,
        on_rename=on_rename,
    )
    view.pack(fill=tk.BOTH, expand=True)
    view.set_phone(demo_phones[idx])

    def toggle():
        nonlocal idx
        idx = (idx + 1) % len(demo_phones)
        view.set_phone(demo_phones[idx])

    btn_next = ttk.Button(root, text="Сменить снимок (Демо)", command=toggle)
    btn_next.pack(side=tk.BOTTOM, pady=6)

    root.mainloop()


if __name__ == "__main__":
    _run_demo()
