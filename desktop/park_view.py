"""Компонент «Парк» (ParkView) для отображения и управления парком телефонов.

Реализован на базе Tkinter/ttk в соответствии со стратегией docs/desktop-strategy.md.
Обеспечивает компактный список, поиск, фильтр «Требуют внимания», стабильные ID,
сохранение отключённых устройств со статусом «Нет связи», управление клавиатурой
и запуск сценариев для выбранных видимых целей.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from datetime import datetime
import inspect
import tkinter as tk
from tkinter import messagebox, simpledialog, ttk
from typing import Any, Callable, Sequence

from desktop import theme
from desktop.device_groups import DeviceGroupError, DeviceGroupStore


@dataclass
class DeviceRow:
    """Снимок состояния отдельного устройства в Парке."""

    device_id: str
    name: str | None = None
    model: str | None = None
    status: str = "Готов · USB"
    battery: int | None = None
    last_seen: str | None = None
    usb_info: str | None = None
    product: str | None = None
    device_code: str | None = None
    transport_id: str | None = None

    @property
    def serial(self) -> str:
        return self.device_id

    @property
    def state_display(self) -> str:
        return self.status or ""

    @property
    def state(self) -> str:
        if not self.is_ready:
            st = (self.status or "").lower()
            if "авториз" in st or "допуск" in st:
                return "unauthorized"
            if "связи" in st or "offline" in st:
                return "offline"
            return "unknown"
        return "device"

    @property
    def is_ready(self) -> bool:
        return (self.status or "").startswith("Готов") or "готов" in (self.status or "").lower()

    @property
    def is_network(self) -> bool:
        return False

    @property
    def connection_type(self) -> str:
        return "USB"

    @property
    def model_display(self) -> str:
        return self.model or self.device_id

    @classmethod
    def from_raw(cls, item: dict[str, Any] | DeviceRow) -> DeviceRow:
        """Создает DeviceRow из словаря или другого объекта с нужными полями."""
        if isinstance(item, cls):
            return item
        if hasattr(item, "__dataclass_fields__"):
            return cls(
                device_id=str(getattr(item, "device_id", getattr(item, "serial", ""))),
                name=getattr(item, "name", None),
                model=getattr(item, "model", None),
                status=str(getattr(item, "status", getattr(item, "state_display", "Готов · USB"))),
                battery=getattr(item, "battery", getattr(item, "battery_level", None)),
                last_seen=getattr(item, "last_seen", None),
                usb_info=getattr(item, "usb_info", None),
                product=getattr(item, "product", None),
                device_code=getattr(item, "device_code", None),
                transport_id=getattr(item, "transport_id", None),
            )
        if isinstance(item, dict):
            return cls(
                device_id=str(item["device_id"]),
                name=item.get("name"),
                model=item.get("model"),
                status=str(item.get("status", "Готов · USB")),
                battery=item.get("battery"),
                last_seen=item.get("last_seen"),
            )
        raise TypeError(f"Неподдерживаемый тип описания устройства: {type(item)!r}")


def is_needs_attention(row: DeviceRow) -> bool:
    """Определяет, требует ли устройство внимания оператора."""
    status_lower = (row.status or "").lower()
    attention_markers = (
        "нет связи",
        "отключ",
        "offline",
        "unauthorized",
        "внимани",
        "требует",
        "сбой",
        "ошибк",
        "питани",
        "не авторизован",
        "авторизац",
        "не подтверждён",
        "неоднознач",
    )
    if any(marker in status_lower for marker in attention_markers):
        return True
    if row.battery is not None and row.battery < 20:
        return True
    return False


class ParkView(ttk.Frame):
    """Виджет «Парк» со списком телефонов, фильтрами и действиями."""

    FILTER_ALL = "all"
    FILTER_ATTENTION = "attention"

    def __init__(
        self,
        parent: tk.Misc,
        *,
        on_open_screen: Callable[[str], None] | None = None,
        on_run_script: Callable[..., None] | None = None,
        on_setup: Callable[[], None] | None = None,
        group_store: DeviceGroupStore | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(parent, **kwargs)
        self.on_open_screen = on_open_screen
        self.on_run_script = on_run_script
        self.on_setup = on_setup
        self._group_store = group_store if group_store is not None else DeviceGroupStore()

        # Внутреннее состояние устройств, индексированное по стабильному device_id
        self._devices: dict[str, DeviceRow] = {}
        self._selected_ids: set[str] = set()

        # Параметры фильтрации, групп и поиска
        self._search_var = tk.StringVar(master=self, value="")
        self._filter_mode = self.FILTER_ALL
        self._groups: dict[str, tuple[str, ...]] = {}
        self._active_group: str | None = None
        self._group_error: str = ""
        self._last_excluded_targets: list[dict[str, str]] = []

        self._create_widgets()
        self._bind_events()
        self.reload_groups()
        self._refresh_view()

    # -------------------------------------------------------------------------
    # Построение интерфейса
    # -------------------------------------------------------------------------

    def _create_widgets(self) -> None:
        # Верхняя панель инструментов и фильтров
        self._toolbar = ttk.Frame(self, padding="6 6 6 6")
        self._toolbar.pack(fill=tk.X, side=tk.TOP)

        self._badge_ready = ttk.Label(
            self._toolbar,
            text="Готовы 0",
            style="Success.TLabel",
            font=theme.SMALL_FONT,
        )
        self._badge_ready.pack(side=tk.LEFT, padx=(0, 6))

        self._badge_attention = ttk.Label(
            self._toolbar,
            text="Нужны действия 0",
            style="Warning.TLabel",
            font=theme.SMALL_FONT,
        )
        self._badge_attention.pack(side=tk.LEFT, padx=(0, 14))

        # Переключатель фильтров
        self._btn_filter_all = ttk.Button(
            self._toolbar,
            text="Все",
            style="Primary.TButton",
            command=lambda: self.set_filter_mode(self.FILTER_ALL),
        )
        self._btn_filter_all.pack(side=tk.LEFT, padx=(0, 4))

        self._btn_filter_attention = ttk.Button(
            self._toolbar,
            text="Требуют внимания",
            style="Quiet.TButton",
            command=lambda: self.set_filter_mode(self.FILTER_ATTENTION),
        )
        self._btn_filter_attention.pack(side=tk.LEFT, padx=(0, 10))

        # Фильтр и управление группами
        groups_toolbar = ttk.Frame(self, padding="6 0 6 6")
        groups_toolbar.pack(fill=tk.X, side=tk.TOP)
        self._lbl_group_title = ttk.Label(
            groups_toolbar,
            text="Группа:",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
        )
        self._lbl_group_title.pack(side=tk.LEFT, padx=(4, 4))

        self._group_combobox = ttk.Combobox(
            groups_toolbar,
            state="readonly",
            width=14,
        )
        self._group_combobox.pack(side=tk.LEFT, padx=(0, 6))
        self._group_combobox.bind("<<ComboboxSelected>>", self._on_group_combobox_selected)

        self._btn_manage_groups = ttk.Button(
            groups_toolbar,
            text="Управлять группами…",
            style="Quiet.TButton",
            command=self.open_group_manager,
        )
        self._btn_manage_groups.pack(side=tk.LEFT, padx=(0, 6))

        self._lbl_group_error = ttk.Label(
            groups_toolbar,
            text="",
            style="Warning.TLabel",
            font=theme.SMALL_FONT,
            wraplength=360,
        )
        self._lbl_group_error.pack(side=tk.LEFT, padx=(0, 6))

        if self.on_setup:
            self._btn_setup = ttk.Button(
                self._toolbar, text="Подключить телефон…", command=self.on_setup,
            )
            self._btn_setup.pack(side=tk.RIGHT, padx=(8, 2))

        # Поле поиска справа
        self._search_entry = ttk.Entry(
            groups_toolbar,
            textvariable=self._search_var,
            width=16,
        )
        self._search_entry.pack(side=tk.RIGHT, padx=(4, 2))
        self._search_var.trace_add("write", lambda *_: self._refresh_view())

        search_icon = ttk.Label(
            groups_toolbar,
            text="Поиск:",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
        )
        search_icon.pack(side=tk.RIGHT, padx=(0, 4))

        # Основная область таблицы
        table_area = ttk.Frame(self)
        table_area.pack(fill=tk.BOTH, expand=True, side=tk.TOP)
        self.details_host = ttk.Frame(table_area)
        self.details_host.pack(side=tk.RIGHT, fill=tk.Y)
        self._table_frame = ttk.Frame(table_area, padding="6 0 6 0")
        self._table_frame.pack(fill=tk.BOTH, expand=True, side=tk.LEFT)

        columns = ("check", "device", "status", "battery", "last_seen")
        self.tree = ttk.Treeview(
            self._table_frame,
            columns=columns,
            show="headings",
            selectmode="browse",
            height=8,
        )

        self.tree.heading("check", text="[✓]", anchor=tk.CENTER)
        self.tree.heading("device", text="Устройство", anchor=tk.W)
        self.tree.heading("status", text="Связь и готовность", anchor=tk.W)
        self.tree.heading("battery", text="Заряд", anchor=tk.CENTER)
        self.tree.heading("last_seen", text="Свежесть", anchor=tk.CENTER)

        self.tree.column("check", width=42, minwidth=36, stretch=False, anchor=tk.CENTER)
        self.tree.column("device", width=220, minwidth=140, stretch=True, anchor=tk.W)
        self.tree.column("status", width=190, minwidth=130, stretch=True, anchor=tk.W)
        self.tree.column("battery", width=80, minwidth=65, stretch=False, anchor=tk.CENTER)
        self.tree.column("last_seen", width=120, minwidth=90, stretch=False, anchor=tk.CENTER)

        scrollbar = ttk.Scrollbar(
            self._table_frame,
            orient=tk.VERTICAL,
            command=self.tree.yview,
        )
        self.tree.configure(yscrollcommand=scrollbar.set)

        self.tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrollbar.pack(side=tk.RIGHT, fill=tk.Y)

        # Плашка пустого состояния
        self._empty_label = ttk.Label(
            self._table_frame,
            text="Нет подключенных устройств",
            font=theme.BODY_FONT,
            style="Status.TLabel",
        )

        # Нижняя панель действий и счетчиков
        self._bottom_bar = ttk.Frame(self, padding="8 8 8 8")
        self._bottom_bar.pack(fill=tk.X, side=tk.BOTTOM, before=table_area)

        self._selection_counter_label = ttk.Label(
            self._bottom_bar,
            text="Выбрано 0 (скрыто 0)",
            style="Header.TLabel",
        )
        self._selection_counter_label.pack(side=tk.LEFT, padx=(4, 10))

        self._btn_select_visible = ttk.Button(
            self._bottom_bar,
            text="Выбрать видимые",
            style="Quiet.TButton",
            command=self.select_all_visible,
        )
        self._btn_select_visible.pack(side=tk.LEFT, padx=(0, 4))

        self._btn_deselect_all = ttk.Button(
            self._bottom_bar,
            text="Снять выбор",
            style="Quiet.TButton",
            command=self.deselect_all,
        )
        self._btn_deselect_all.pack(side=tk.LEFT, padx=(0, 8))

        # Кнопки запуска и экрана справа
        self._btn_run_script = ttk.Button(
            self._bottom_bar,
            text="Запустить сценарий…",
            style="Primary.TButton",
            command=self.run_script_for_selected,
        )
        self._btn_run_script.pack(side=tk.RIGHT, padx=(4, 2))

        self._btn_open_screen = ttk.Button(
            self._bottom_bar,
            text="Экран телефона",
            style="TButton",
            command=self.open_focused_screen,
        )
        self._btn_open_screen.pack(side=tk.RIGHT, padx=(0, 4))

    # -------------------------------------------------------------------------
    # Привязка событий
    # -------------------------------------------------------------------------

    def _bind_events(self) -> None:
        self.tree.bind("<Button-1>", self._on_tree_click)
        self.tree.bind("<Double-Button-1>", self._on_tree_double_click)
        self.tree.bind("<space>", self._on_tree_space)
        self.tree.bind("<Return>", self._on_tree_return)

        # Горячие клавиши поиска
        for widget in (self.tree, self._search_entry):
            if self.tk.call("tk", "windowingsystem") == "aqua":
                widget.bind("<Command-f>", self._on_shortcut_find)
            widget.bind("<Control-f>", self._on_shortcut_find)
        self._search_entry.bind("<Escape>", self._on_search_escape)

    def _on_shortcut_find(self, _event: tk.Event) -> str:
        self._search_entry.focus_set()
        self._search_entry.selection_range(0, tk.END)
        return "break"

    def _on_search_escape(self, _event: tk.Event) -> str:
        self._search_var.set("")
        self.tree.focus_set()
        return "break"

    def _on_tree_click(self, event: tk.Event) -> None:
        region = self.tree.identify("region", event.x, event.y)
        row_id = self.tree.identify_row(event.y)
        col_id = self.tree.identify_column(event.x)
        if region == "cell" and row_id:
            # Клик по колонке с чекбоксом (#1) переключает выбор
            if col_id == "#1":
                self.toggle_selection(row_id)
                return

    def _on_tree_double_click(self, event: tk.Event) -> None:
        row_id = self.tree.identify_row(event.y)
        if row_id:
            self._trigger_open_screen(row_id)

    def _on_tree_space(self, _event: tk.Event) -> str:
        focused = self.tree.focus()
        if focused:
            self.toggle_selection(focused)
        return "break"

    def _on_tree_return(self, _event: tk.Event) -> str:
        focused = self.tree.focus()
        if focused:
            self._trigger_open_screen(focused)
        return "break"

    def _trigger_open_screen(self, device_id: str) -> None:
        if callable(self.on_open_screen):
            self.on_open_screen(device_id)

    # -------------------------------------------------------------------------
    # Управление данными и обновлением
    # -------------------------------------------------------------------------

    def set_devices(self, rows: Sequence[dict[str, Any] | DeviceRow]) -> None:
        """Обновляет состояние устройств по стабильному device_id.

        Устройства, отсутствующие во входящем списке rows, не удаляются,
        а сохраняются со статусом «Нет связи» и временем последнего наблюдения.
        Существующий выбор сохраняется.
        """
        incoming_rows = [DeviceRow.from_raw(r) for r in rows]
        incoming_ids = {r.device_id for r in incoming_rows}

        current_time_str = datetime.now().strftime("%H:%M:%S")

        # 1. Обновляем или добавляем входящие устройства
        for row in incoming_rows:
            dev_id = row.device_id
            existing = self._devices.get(dev_id)
            if existing is not None:
                # Обновляем поля существующего устройства
                existing.name = row.name if row.name is not None else existing.name
                existing.model = row.model if row.model is not None else existing.model
                existing.status = row.status
                existing.battery = row.battery if row.battery is not None else existing.battery
                existing.last_seen = row.last_seen or existing.last_seen or current_time_str
            else:
                last_seen = row.last_seen or current_time_str
                self._devices[dev_id] = DeviceRow(
                    device_id=dev_id,
                    name=row.name,
                    model=row.model,
                    status=row.status,
                    battery=row.battery,
                    last_seen=last_seen,
                )

        # 2. Обрабатываем отключённые устройства (были известны, но пропали из rows)
        for dev_id, dev in self._devices.items():
            if dev_id not in incoming_ids:
                dev.status = "Нет связи"
                if not dev.last_seen:
                    dev.last_seen = current_time_str

        self._refresh_view()

    def set_filter_mode(self, mode: str) -> None:
        """Переключает режим фильтрации ('all' или 'attention')."""
        self._filter_mode = mode
        if mode == self.FILTER_ATTENTION:
            self._btn_filter_all.configure(style="Quiet.TButton")
            self._btn_filter_attention.configure(style="Primary.TButton")
        else:
            self._btn_filter_all.configure(style="Primary.TButton")
            self._btn_filter_attention.configure(style="Quiet.TButton")
        self._refresh_view()

    def set_search_query(self, query: str) -> None:
        """Программно задает поисковый запрос."""
        self._search_var.set(query)

    # -------------------------------------------------------------------------
    # Фильтрация и отображение
    # -------------------------------------------------------------------------

    def _matches_filters(self, row: DeviceRow) -> bool:
        """Проверяет соответствие строки текущим фильтрам и поиску."""
        # 1. Фильтр активной группы
        if self._active_group is not None:
            group_serials = self._groups.get(self._active_group, ())
            if row.device_id not in group_serials:
                return False

        # 2. Фильтр режима
        if self._filter_mode == self.FILTER_ATTENTION and not is_needs_attention(row):
            return False

        # 3. Поисковый запрос
        query = self._search_var.get().strip().lower()
        if query:
            searchable = (
                f"{row.device_id} {row.name or ''} {row.model or ''} {row.status or ''}"
            ).lower()
            if query not in searchable:
                return False

        return True

    def visible_devices(self) -> list[DeviceRow]:
        """Возвращает список устройств, проходящих текущую фильтрацию."""
        return [dev for dev in self._devices.values() if self._matches_filters(dev)]

    def all_devices(self) -> list[DeviceRow]:
        """Возвращает список всех известных устройств."""
        return list(self._devices.values())

    def get_device(self, device_id: str) -> DeviceRow | None:
        """Возвращает устройство по stable ID."""
        return self._devices.get(device_id)

    def set_names(self, names: dict[str, str]) -> None:
        changed = False
        for device in self._devices.values():
            name = names.get(device.device_id)
            if device.name != name:
                device.name = name
                changed = True
        if changed:
            self._refresh_view()

    def _refresh_view(self) -> None:
        """Синхронизирует Treeview и счетчики с текущими данными."""
        # Сохраняем фокус, если он был
        prev_focus = self.tree.focus()

        visible = self.visible_devices()
        visible_ids = {d.device_id for d in visible}

        # Обновляем Treeview по стабильному ID
        existing_items = set(self.tree.get_children())
        target_items = [d.device_id for d in visible]

        # Удаляем элементы, которых больше нет в видимом наборе
        for item_id in existing_items - set(target_items):
            self.tree.delete(item_id)

        # Вставляем или обновляем
        for dev in visible:
            dev_id = dev.device_id
            is_sel = dev_id in self._selected_ids
            check_mark = "✓" if is_sel else " "

            # Формирование отображаемых значений
            dev_label = self._format_device_label(dev)
            status_label = self._format_status_label(dev)
            battery_label = f"{dev.battery}%" if dev.battery is not None else "—"
            if dev.status == "Нет связи" and dev.battery is not None:
                battery_label = f"{dev.battery}% (устар.)"
            last_seen_label = dev.last_seen or "—"

            values = (check_mark, dev_label, status_label, battery_label, last_seen_label)

            if dev_id in existing_items:
                self.tree.item(dev_id, values=values)
            else:
                self.tree.insert("", tk.END, iid=dev_id, values=values)

        # Управление пустым состоянием
        if not visible:
            if not self._devices:
                self._empty_label.config(text="Нет подключенных устройств")
            else:
                self._empty_label.config(text="Нет совпадений по фильтру")
            self._empty_label.place(relx=0.5, rely=0.5, anchor=tk.CENTER)
            self._empty_label.lift()
        else:
            self._empty_label.place_forget()

        # Восстановление фокуса
        if prev_focus in visible_ids:
            self.tree.focus(prev_focus)
            if self.tree.selection() != (prev_focus,):
                self.tree.selection_set(prev_focus)
        elif target_items:
            self.tree.focus(target_items[0])
            self.tree.selection_set(target_items[0])

        # Обновление бейджей шапки
        ready_count = sum(1 for d in self._devices.values() if d.status.startswith("Готов"))
        attention_count = sum(1 for d in self._devices.values() if is_needs_attention(d))
        self._badge_ready.config(text=f"Готовы {ready_count}")
        self._badge_attention.config(text=f"Нужны действия {attention_count}")

        # Обновление счетчиков выбора
        self._update_counters(visible_ids)

    def _format_device_label(self, dev: DeviceRow) -> str:
        """Форматирует компактную строку устройства (имя или модель)."""
        if dev.name and dev.model and dev.name != dev.model:
            return f"{dev.name} ({dev.model})"
        return dev.name or dev.model or dev.device_id

    def _format_status_label(self, dev: DeviceRow) -> str:
        """Форматирует статус с пиктограммой готовности."""
        status = dev.status or "Готов · USB"
        if status.startswith("Готов"):
            return f"✓ {status}"
        if status == "Нет связи":
            return f"○ {status}"
        return f"! {status}"

    def _is_device_ready(self, device_id: str) -> bool:
        """Проверяет, готово ли устройство к запуску сценария."""
        dev = self._devices.get(device_id)
        if dev is None:
            return False
        return (dev.status or "").startswith("Готов")

    def _update_counters(self, visible_ids: set[str]) -> None:
        """Обновляет счетчики выбранных, скрытых и недоступных отметок."""
        total_selected = len(self._selected_ids)
        visible_selected = len(self._selected_ids & visible_ids)
        hidden_selected = total_selected - visible_selected
        unavailable_selected = sum(
            1 for d_id in self._selected_ids if not self._is_device_ready(d_id)
        )

        self._selection_counter_label.config(
            text=f"Выбрано {visible_selected} (скрыто {hidden_selected}) · Недоступно {unavailable_selected}"
        )

        # Кнопка запуска активна только если выбрано хотя бы одно видимое устройство
        if visible_selected > 0 and self.on_run_script is not None:
            self._btn_run_script.state(["!disabled"])
        else:
            self._btn_run_script.state(["disabled"])

    def get_selection_counters(self) -> dict[str, int]:
        """Возвращает значения трёх счетчиков выбора:
        - marked: сколько телефонов отмечено (всего)
        - visible: сколько отмеченных видно в текущем фильтре
        - hidden: сколько отмеченных скрыто текущими фильтрами
        - unavailable: сколько сейчас недоступно для запуска
        """
        visible_ids = {d.device_id for d in self.visible_devices()}
        total_selected = len(self._selected_ids)
        visible_selected = len(self._selected_ids & visible_ids)
        hidden_selected = total_selected - visible_selected
        unavailable_selected = sum(
            1 for d_id in self._selected_ids if not self._is_device_ready(d_id)
        )
        return {
            "marked": total_selected,
            "visible": visible_selected,
            "hidden": hidden_selected,
            "unavailable": unavailable_selected,
        }

    def get_selection_counters_tuple(self) -> tuple[int, int, int]:
        """Возвращает кортеж (отмечено, скрыто, недоступно)."""
        c = self.get_selection_counters()
        return (c["marked"], c["hidden"], c["unavailable"])

    # -------------------------------------------------------------------------
    # Публичные методы выбора
    # -------------------------------------------------------------------------

    def select_device(self, device_id: str, selected: bool = True) -> None:
        """Выбирает или снимает выбор с устройства."""
        if selected:
            self._selected_ids.add(device_id)
        else:
            self._selected_ids.discard(device_id)
        self._refresh_view()

    def toggle_selection(self, device_id: str) -> None:
        """Переключает отметку выбора для конкретного устройства."""
        if device_id in self._selected_ids:
            self._selected_ids.remove(device_id)
        else:
            self._selected_ids.add(device_id)
        self._refresh_view()

    def select_all_visible(self) -> None:
        """Отмечает все видимые в текущем фильтре устройства."""
        visible_ids = {d.device_id for d in self.visible_devices()}
        self._selected_ids.update(visible_ids)
        self._refresh_view()

    def deselect_all(self) -> None:
        """Снимает выбор со всех устройств (включая скрытые)."""
        self._selected_ids.clear()
        self._refresh_view()

    def selected_device_ids(self) -> list[str]:
        """Возвращает все выбранные ID (включая скрытые) в стабильном порядке."""
        ordered = [d_id for d_id in self._devices if d_id in self._selected_ids]
        remainder = [d_id for d_id in self._selected_ids if d_id not in self._devices]
        return ordered + remainder

    def visible_selected_device_ids(self) -> list[str]:
        """Возвращает только видимые выбранные ID."""
        visible_ids = {d.device_id for d in self.visible_devices()}
        return [d_id for d_id in self._selected_ids if d_id in visible_ids]

    # -------------------------------------------------------------------------
    # Управление сохранёнными группами
    # -------------------------------------------------------------------------

    def reload_groups(self) -> None:
        """Загружает список сохранённых групп из хранилища.

        При ошибке чтения сохраняет последнюю доступную информацию
        и отображает причину рядом с действием.
        """
        try:
            self._groups = self._group_store.list_groups()
            self._group_error = ""
            if hasattr(self, "_lbl_group_error"):
                self._lbl_group_error.configure(text="")
        except (DeviceGroupError, Exception) as exc:
            self._group_error = str(exc)
            if hasattr(self, "_lbl_group_error"):
                self._lbl_group_error.configure(text=f"⚠ {exc}")

        if hasattr(self, "_group_combobox"):
            values = ["Все устройства"] + sorted(self._groups.keys())
            self._group_combobox.configure(values=values)
            if self._active_group and self._active_group in self._groups:
                self._group_combobox.set(self._active_group)
            else:
                self._active_group = None
                self._group_combobox.set("Все устройства")

    def _on_group_combobox_selected(self, _event: tk.Event | None = None) -> None:
        val = self._group_combobox.get()
        if val == "Все устройства" or not val:
            self.select_group(None)
        else:
            self.select_group(val)

    def select_group(self, group_name: str | None) -> None:
        """Выбирает активную группу для фильтрации парка.

        При открытии группы показывает весь сохранённый состав:
        телефон без связи остаётся в составе, даже если с момента запуска приложения
        его ещё не подключали.
        """
        if group_name and group_name in self._groups:
            self._active_group = group_name
            # Обеспечиваем присутствие всех членов группы в _devices
            for serial in self._groups[group_name]:
                if serial not in self._devices:
                    self._devices[serial] = DeviceRow(
                        device_id=serial,
                        name=None,
                        model=None,
                        status="Нет связи",
                        battery=None,
                        last_seen=None,
                    )
        else:
            self._active_group = None

        if hasattr(self, "_group_combobox"):
            self._group_combobox.set(self._active_group or "Все устройства")
        self._refresh_view()

    def create_group_from_selected(self, name: str) -> None:
        """Создает группу из отмеченных телефонов с сохранением точных ID."""
        selected = self.selected_device_ids()
        if not selected:
            raise DeviceGroupError("Отметьте телефоны в «Парке» для создания группы")
        try:
            self._group_store.create(name, selected)
            self.reload_groups()
            self.select_group(name.strip())
        except (DeviceGroupError, Exception) as exc:
            self._group_error = str(exc)
            if hasattr(self, "_lbl_group_error"):
                self._lbl_group_error.configure(text=f"⚠ {exc}")
            raise

    def rename_group(self, old_name: str, new_name: str) -> None:
        """Переименовывает группу с сохранением состава."""
        try:
            self._group_store.rename(old_name, new_name)
            was_active = (self._active_group == old_name)
            self.reload_groups()
            if was_active:
                self.select_group(new_name.strip())
        except (DeviceGroupError, Exception) as exc:
            self._group_error = str(exc)
            if hasattr(self, "_lbl_group_error"):
                self._lbl_group_error.configure(text=f"⚠ {exc}")
            raise

    def update_group_members(self, name: str, serials: Sequence[str] | None = None) -> None:
        """Обновляет состав группы. Если serials не переданы, использует отмеченные в Парке."""
        if serials is None:
            serials = self.selected_device_ids()
        if not serials:
            raise DeviceGroupError("Выберите телефоны для сохранения в группу")
        try:
            self._group_store.update(name, serials)
            self.reload_groups()
            if self._active_group == name:
                self.select_group(name)
        except (DeviceGroupError, Exception) as exc:
            self._group_error = str(exc)
            if hasattr(self, "_lbl_group_error"):
                self._lbl_group_error.configure(text=f"⚠ {exc}")
            raise

    def delete_group(self, name: str) -> None:
        """Удаляет группу из хранилища."""
        try:
            self._group_store.delete(name)
            if self._active_group == name:
                self._active_group = None
            self.reload_groups()
            self._refresh_view()
        except (DeviceGroupError, Exception) as exc:
            self._group_error = str(exc)
            if hasattr(self, "_lbl_group_error"):
                self._lbl_group_error.configure(text=f"⚠ {exc}")
            raise

    def get_active_group(self) -> str | None:
        """Возвращает название текущей выбранной группы."""
        return self._active_group

    def get_group_error(self) -> str:
        """Возвращает текст последней ошибки работы с группами."""
        return self._group_error

    def get_groups(self) -> dict[str, tuple[str, ...]]:
        """Возвращает текущие сохранённые группы."""
        return dict(self._groups)

    def open_group_manager(self) -> GroupManagerDialog:
        """Открывает диалог управления группами."""
        return GroupManagerDialog(self)

    # -------------------------------------------------------------------------
    # Действия и запуск сценариев
    # -------------------------------------------------------------------------

    def open_focused_screen(self) -> None:
        """Открывает экран выбранного/сфокусированного в таблице устройства."""
        focused = self.tree.focus()
        if focused and focused in self._devices:
            self._trigger_open_screen(focused)

    def get_launch_targets_and_excluded(self) -> tuple[list[str], list[dict[str, str]]]:
        """Разделяет отмеченные цели на готовые к запуску и исключённые с причинами.

        В форму подтверждения попадают только видимые, отмеченные и готовые по USB цели.
        Перед подтверждением показываются причины исключения:
        - какие телефоны не вошли из-за фильтров и поиска;
        - какие телефоны не вошли из-за статуса.
        """
        visible_ids = {d.device_id for d in self.visible_devices()}
        ready_targets: list[str] = []
        excluded: list[dict[str, str]] = []

        for d_id in self._selected_ids:
            dev = self._devices.get(d_id)
            dev_name = (dev.name or dev.model or d_id) if dev else d_id

            if d_id not in visible_ids:
                excluded.append({
                    "device_id": d_id,
                    "name": dev_name,
                    "reason": "Скрыто фильтром или поиском",
                })
            elif dev is None or not self._is_device_ready(d_id):
                status = dev.status if dev else "Неизвестно"
                excluded.append({
                    "device_id": d_id,
                    "name": dev_name,
                    "reason": f"Не готов ({status})",
                })
            else:
                ready_targets.append(d_id)

        return ready_targets, excluded

    def get_last_excluded_targets(self) -> list[dict[str, str]]:
        """Возвращает последний сформированный список исключённых целей."""
        return list(self._last_excluded_targets)

    def run_script_for_selected(self) -> None:
        """Запускает сценарий только для видимых, отмеченных и готовых по USB целей."""
        ready_targets, excluded = self.get_launch_targets_and_excluded()
        self._last_excluded_targets = excluded

        if not ready_targets and not excluded:
            return

        if callable(self.on_run_script):
            self._invoke_on_run_script(ready_targets, excluded)

    def _invoke_on_run_script(self, ready_targets: list[str], excluded: list[dict[str, str]]) -> None:
        """Вызывает on_run_script с поддержкой сигнатур (targets, excluded) и (targets)."""
        try:
            signature = inspect.signature(self.on_run_script)
        except (TypeError, ValueError):
            self.on_run_script(ready_targets)
            return
        positional = [
            parameter for parameter in signature.parameters.values()
            if parameter.kind in (inspect.Parameter.POSITIONAL_ONLY, inspect.Parameter.POSITIONAL_OR_KEYWORD)
        ]
        if len(positional) >= 2:
            self.on_run_script(ready_targets, excluded)
        elif "excluded" in signature.parameters:
            self.on_run_script(ready_targets, excluded=excluded)
        else:
            self.on_run_script(ready_targets)


class GroupManagerDialog(tk.Toplevel):
    """Диалог «Управление группами» в «Парке».

    Обеспечивает:
    - создание группы из отмеченных в Парке телефонов;
    - переименование группы;
    - изменение состава группы (сохранение отмеченных);
    - удаление группы с явным подтверждением;
    - отображение точных serial и локальных имен устройств;
    - вывод причины ошибки чтения/записи рядом с действиями.
    """

    def __init__(self, master: ParkView) -> None:
        super().__init__(master)
        self.park_view = master
        self.title("Управление группами")
        self.geometry("650x380")
        self.minsize(650, 320)
        try:
            self.transient(master.winfo_toplevel())
        except Exception:
            pass
        try:
            self.grab_set()
        except Exception:
            pass

        self.bind("<Escape>", lambda _e: self.destroy())

        # Верхний заголовок
        header = ttk.Frame(self, padding="10 8 10 4")
        header.pack(fill=tk.X)
        ttk.Label(
            header,
            text="Сохранённые группы телефонов",
            font=theme.BOLD_FONT,
            style="Header.TLabel",
        ).pack(side=tk.LEFT)

        # Основная область: слева группы, справа состав
        panes = ttk.Frame(self, padding="10 4 10 4")
        panes.pack(fill=tk.BOTH, expand=True)

        left_frame = ttk.LabelFrame(panes, text="Группы", padding=6)
        left_frame.pack(side=tk.LEFT, fill=tk.BOTH, expand=True, padx=(0, 6))

        self.group_listbox = tk.Listbox(
            left_frame,
            selectmode=tk.SINGLE,
            exportselection=False,
            font=theme.BODY_FONT,
            bg=theme.RECESS,
            fg=theme.TEXT,
            selectbackground=theme.ACCENT,
            selectforeground=theme.ACCENT_INK,
            relief=tk.FLAT,
            highlightthickness=1,
            highlightcolor=theme.ACCENT,
            highlightbackground=theme.BORDER,
        )
        group_scroll = ttk.Scrollbar(left_frame, orient=tk.VERTICAL, command=self.group_listbox.yview)
        self.group_listbox.configure(yscrollcommand=group_scroll.set)
        self.group_listbox.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        group_scroll.pack(side=tk.RIGHT, fill=tk.Y)
        self.group_listbox.bind("<<ListboxSelect>>", self._on_group_selected)

        right_frame = ttk.LabelFrame(panes, text="Состав выбранной группы", padding=6)
        right_frame.pack(side=tk.RIGHT, fill=tk.BOTH, expand=True, padx=(6, 0))

        self.members_tree = ttk.Treeview(
            right_frame,
            columns=("name", "serial"),
            show="headings",
            selectmode="none",
        )
        self.members_tree.heading("name", text="Имя / Модель", anchor=tk.W)
        self.members_tree.heading("serial", text="ID (Serial)", anchor=tk.W)
        self.members_tree.column("name", width=140, minwidth=100, anchor=tk.W)
        self.members_tree.column("serial", width=120, minwidth=80, anchor=tk.W)
        members_scroll = ttk.Scrollbar(right_frame, orient=tk.VERTICAL, command=self.members_tree.yview)
        self.members_tree.configure(yscrollcommand=members_scroll.set)
        self.members_tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        members_scroll.pack(side=tk.RIGHT, fill=tk.Y)

        # Нижняя панель действий
        btn_bar = ttk.Frame(self, padding="10 6 10 4")
        btn_bar.pack(fill=tk.X)

        self.btn_create = ttk.Button(
            btn_bar,
            text="Создать из отмеченных…",
            style="Primary.TButton",
            command=self._on_create,
        )
        self.btn_create.pack(side=tk.LEFT, padx=(0, 6))

        self.btn_rename = ttk.Button(
            btn_bar,
            text="Переименовать…",
            style="Quiet.TButton",
            command=self._on_rename,
        )
        self.btn_rename.pack(side=tk.LEFT, padx=(0, 6))

        self.btn_update = ttk.Button(
            btn_bar,
            text="Изменить состав…",
            style="Quiet.TButton",
            command=self._on_update,
        )
        self.btn_update.pack(side=tk.LEFT, padx=(0, 6))

        self.btn_delete = ttk.Button(
            btn_bar,
            text="Удалить",
            style="Quiet.TButton",
            command=self._on_delete,
        )
        self.btn_delete.pack(side=tk.LEFT, padx=(0, 6))

        btn_close = ttk.Button(
            btn_bar,
            text="Закрыть",
            style="TButton",
            command=self.destroy,
        )
        btn_close.pack(side=tk.RIGHT)

        # Строка статуса / ошибки
        self.lbl_status = ttk.Label(
            self,
            text="",
            style="Warning.TLabel",
            font=theme.SMALL_FONT,
            padding="10 0 10 8",
        )
        self.lbl_status.pack(fill=tk.X)

        self._refresh_groups()

    def _refresh_groups(self, select_name: str | None = None) -> None:
        """Обновляет список групп и выделяет указанную или текущую группу."""
        self.lbl_status.configure(text="")
        groups = self.park_view.get_groups()
        self.group_listbox.delete(0, tk.END)

        names = sorted(groups.keys())
        target_index = -1
        for idx, name in enumerate(names):
            self.group_listbox.insert(tk.END, name)
            if select_name and name == select_name:
                target_index = idx

        if names:
            if target_index >= 0:
                self.group_listbox.selection_set(target_index)
                self.group_listbox.see(target_index)
            else:
                self.group_listbox.selection_set(0)
            self._render_selected_group_members()
        else:
            self._clear_members()

    def _get_selected_group_name(self) -> str | None:
        sel = self.group_listbox.curselection()
        if not sel:
            return None
        return self.group_listbox.get(sel[0])

    def _on_group_selected(self, _event: tk.Event | None = None) -> None:
        self._render_selected_group_members()

    def _render_selected_group_members(self) -> None:
        self._clear_members()
        group_name = self._get_selected_group_name()
        if not group_name:
            return

        groups = self.park_view.get_groups()
        serials = groups.get(group_name, ())
        for serial in serials:
            dev = self.park_view.get_device(serial)
            dev_name = (dev.name or dev.model or serial) if dev else serial
            self.members_tree.insert("", tk.END, values=(dev_name, serial))

    def _clear_members(self) -> None:
        for item in self.members_tree.get_children():
            self.members_tree.delete(item)

    def _on_create(self) -> None:
        selected = self.park_view.selected_device_ids()
        if not selected:
            messagebox.showinfo(
                "Создать группу",
                "Отметьте телефоны в «Парке», чтобы создать из них группу.",
                parent=self,
            )
            return
        name = simpledialog.askstring("Создать группу", "Название новой группы:", parent=self)
        if not name:
            return
        try:
            self.park_view.create_group_from_selected(name)
            self._refresh_groups(select_name=name.strip())
        except DeviceGroupError as exc:
            self.lbl_status.configure(text=f"⚠ {exc}")

    def _on_rename(self) -> None:
        group = self._get_selected_group_name()
        if not group:
            messagebox.showinfo("Переименовать группу", "Выберите группу в списке.", parent=self)
            return
        new_name = simpledialog.askstring(
            "Переименовать группу",
            "Новое название группы:",
            initialvalue=group,
            parent=self,
        )
        if not new_name or new_name.strip() == group:
            return
        try:
            self.park_view.rename_group(group, new_name.strip())
            self._refresh_groups(select_name=new_name.strip())
        except DeviceGroupError as exc:
            self.lbl_status.configure(text=f"⚠ {exc}")

    def _on_update(self) -> None:
        group = self._get_selected_group_name()
        if not group:
            messagebox.showinfo("Изменить состав", "Выберите группу в списке.", parent=self)
            return
        selected = self.park_view.selected_device_ids()
        if not selected:
            messagebox.showinfo(
                "Изменить состав",
                "Отметьте нужные телефоны в «Парке», затем нажмите «Изменить состав».",
                parent=self,
            )
            return
        if not messagebox.askyesno(
            "Изменить состав",
            f"Заменить состав группы «{group}» на отмеченные в «Парке» ({len(selected)} телефонов)?",
            parent=self,
        ):
            return
        try:
            self.park_view.update_group_members(group, selected)
            self._refresh_groups(select_name=group)
        except DeviceGroupError as exc:
            self.lbl_status.configure(text=f"⚠ {exc}")

    def _on_delete(self) -> None:
        group = self._get_selected_group_name()
        if not group:
            messagebox.showinfo("Удалить группу", "Выберите группу в списке.", parent=self)
            return
        if not messagebox.askyesno(
            "Удалить группу",
            f"Удалить группу «{group}» безвозвратно?",
            parent=self,
        ):
            return
        try:
            self.park_view.delete_group(group)
            self._refresh_groups()
        except DeviceGroupError as exc:
            self.lbl_status.configure(text=f"⚠ {exc}")


# -----------------------------------------------------------------------------
# Демонстрационный запуск компонента
# -----------------------------------------------------------------------------

def run_demo() -> None:
    """Запускает автономное демо ParkView с двумя вымышленными строками."""
    root = tk.Tk()
    root.title("DroidHub · Демо компонента «Парк»")
    root.geometry("720x460")
    root.minsize(520, 340)

    try:
        theme.install(root)
    except Exception:
        pass

    log_frame = ttk.LabelFrame(root, text="Журнал обратных вызовов (демо)", padding=6)
    log_frame.pack(fill=tk.X, side=tk.BOTTOM, padx=10, pady=(0, 8))

    log_label = ttk.Label(log_frame, text="Нажмите клавиши или кнопки управления", style="Status.TLabel")
    log_label.pack(anchor=tk.W)

    def on_open(dev_id: str) -> None:
        dev = park.get_device(dev_id)
        name = dev.name if dev else dev_id
        log_label.config(text=f"▶ on_open_screen: открыт экран {name} ({dev_id})")

    def on_run(targets: list[str]) -> None:
        log_label.config(text=f"⚡ on_run_script: запуск сценария для {targets}")

    park = ParkView(root, on_open_screen=on_open, on_run_script=on_run)
    park.pack(fill=tk.BOTH, expand=True, padx=10, pady=8)

    # Исходные две вымышленные строки
    initial_devices = [
        DeviceRow(
            device_id="d_rmx3690",
            name="A-01",
            model="RMX3690",
            status="Готов · USB",
            battery=86,
            last_seen="17:40:12",
        ),
        DeviceRow(
            device_id="d_2201117ty",
            name="A-02",
            model="2201117TY",
            status="Готов · USB",
            battery=63,
            last_seen="17:40:15",
        ),
    ]
    park.set_devices(initial_devices)

    # Кнопки имитации для демонстрации
    sim_bar = ttk.Frame(root, padding="10 0 10 4")
    sim_bar.pack(fill=tk.X, side=tk.BOTTOM)

    is_disconnected = [False]

    def toggle_disconnect() -> None:
        if not is_disconnected[0]:
            # Имитируем отключение A-02: передаем только A-01
            is_disconnected[0] = True
            btn_sim.config(text="Подключить обратно A-02")
            park.set_devices([initial_devices[0]])
            log_label.config(text="Имитация: кабель A-02 отключен! Строка перешла в «Нет связи».")
        else:
            is_disconnected[0] = False
            btn_sim.config(text="Имитировать отключение A-02")
            park.set_devices(initial_devices)
            log_label.config(text="Имитация: A-02 снова подключен.")

    btn_sim = ttk.Button(sim_bar, text="Имитировать отключение A-02", command=toggle_disconnect)
    btn_sim.pack(side=tk.LEFT, padx=4)

    help_hint = ttk.Label(
        sim_bar,
        text="Клавиатура: [Пробел] — выбор, [Enter] — экран, [⌘F] — поиск",
        style="Status.TLabel",
        font=theme.SMALL_FONT,
    )
    help_hint.pack(side=tk.RIGHT, padx=4)

    root.mainloop()


if __name__ == "__main__":
    run_demo()
