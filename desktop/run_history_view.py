"""Виджет «История запусков» (RunHistoryView) для вкладки «Скрипты».

Отображает список завершенных и текущих запусков сценариев:
- новые запуски первыми;
- местное локальное время создания;
- человекочитаемые названия сценариев и статусов;
- количество целевых телефонов;
- открытие отчёта по Enter и двойному клику;
- сохранение выделения по run_id при обновлении списка;
- поддержка пустого состояния, отображения ошибок чтения, кнопок «Обновить» и «Ещё».
"""

from __future__ import annotations

from datetime import datetime
import tkinter as tk
from tkinter import ttk
from typing import Any, Callable, Mapping, Sequence

from desktop import theme

# Человекочитаемые наименования сценариев
SCENARIO_NAMES: dict[str, str] = {
    "readiness": "Проверка готовности",
    "usb_diagnostics": "Диагностика USB",
    "phone_diagnostics": "Диагностика телефона",
    "smoke": "Дымовой тест",
    "diagnostics": "Сбор диагностики",
}

# Человекочитаемые наименования статусов
STATUS_NAMES: dict[str, str] = {
    "succeeded": "✓ Успешно",
    "failed": "✕ Сбой",
    "partial": "⚠ Частично",
    "cancelled": "⏹ Отменено",
    "running": "● Выполняется",
    "queued": "◷ В очереди",
}
STATUS_COLORS = {
    "succeeded": theme.ACCENT,
    "failed": theme.DANGER,
    "partial": theme.WARNING,
    "cancelled": theme.MUTED,
    "running": theme.INFO,
    "queued": theme.MUTED,
}


def _format_local_time(epoch_ms: int | float | None) -> str:
    """Форматирует миллисекунды UTC epoch в местное локальное время."""
    if epoch_ms is None:
        return "—"
    try:
        dt = datetime.fromtimestamp(epoch_ms / 1000)
        return dt.strftime("%Y-%m-%d %H:%M:%S")
    except (TypeError, ValueError, OverflowError, OSError):
        return str(epoch_ms)


def _plural_devices(n: int) -> str:
    """Склонение слова 'телефон'/'устройство'."""
    rem100 = n % 100
    rem10 = n % 10
    if 11 <= rem100 <= 19:
        return f"{n} устройств"
    if rem10 == 1:
        return f"{n} устройство"
    if 2 <= rem10 <= 4:
        return f"{n} устройства"
    return f"{n} устройств"


class RunHistoryView(ttk.Frame):
    """Виджет истории запусков автоматизации.

    Контракт:
        RunHistoryView(parent, *, on_open, on_refresh, on_load_more)
        set_runs(rows, *, has_more=False)
        set_error(message)
    """

    def __init__(
        self,
        parent: tk.Misc,
        *,
        on_open: Callable[[str], None] | None = None,
        on_refresh: Callable[[], None] | None = None,
        on_load_more: Callable[[], None] | None = None,
        on_export: Callable[[str], None] | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(parent, **kwargs)
        self.on_open = on_open
        self.on_refresh = on_refresh
        self.on_load_more = on_load_more
        self.on_export = on_export

        # Внутреннее состояние
        self._runs: list[dict[str, Any]] = []
        self._runs_by_id: dict[str, dict[str, Any]] = {}
        self._has_more: bool = False
        self._last_error: str | None = None

        self._create_widgets()
        self._bind_events()
        self._render_view()

    # -------------------------------------------------------------------------
    # Построение интерфейса
    # -------------------------------------------------------------------------

    def _create_widgets(self) -> None:
        # Верхняя панель заголовка и действий
        self._toolbar = ttk.Frame(self, padding="8 8 8 6")
        self._toolbar.pack(fill=tk.X, side=tk.TOP)

        self._title_label = ttk.Label(
            self._toolbar,
            text="ИСТОРИЯ ЗАПУСКОВ",
            font=theme.BOLD_FONT,
            style="Header.TLabel",
        )
        self._title_label.pack(side=tk.LEFT, padx=(4, 12))

        self._lbl_count = ttk.Label(
            self._toolbar,
            text="Всего: 0",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
        )
        self._lbl_count.pack(side=tk.LEFT, padx=(0, 10))

        # Кнопка «Обновить»
        self._btn_refresh = ttk.Button(
            self._toolbar,
            text="⟳ Обновить",
            style="Quiet.TButton",
            command=self._handle_refresh,
        )
        self._btn_refresh.pack(side=tk.RIGHT, padx=(4, 2))

        # Кнопка «Открыть отчёт»
        self._btn_open = ttk.Button(
            self._toolbar,
            text="Открыть отчёт",
            style="Primary.TButton",
            command=self.open_selected_run,
            state="disabled",
        )
        self._btn_open.pack(side=tk.RIGHT, padx=(4, 6))
        self._btn_export = ttk.Button(
            self._toolbar, text="Экспорт диагностики…", command=self._export_selected, state="disabled",
        )
        if self.on_export:
            self._btn_export.pack(side=tk.RIGHT, padx=(4, 0))

        # Панель ошибки (показывается при вызове set_error)
        self._error_frame = ttk.Frame(self, padding="10 8 10 8")
        self._lbl_error = ttk.Label(
            self._error_frame,
            text="",
            font=theme.BOLD_FONT,
            style="Danger.TLabel",
            wraplength=680,
        )
        self._lbl_error.pack(side=tk.LEFT, fill=tk.X, expand=True)

        self._btn_retry_error = ttk.Button(
            self._error_frame,
            text="Повторить чтение",
            style="Compact.TButton",
            command=self._handle_refresh,
        )
        self._btn_retry_error.pack(side=tk.RIGHT, padx=(8, 0))

        # Основная область таблицы
        self._table_frame = ttk.Frame(self, padding="8 0 8 0")
        self._table_frame.pack(fill=tk.BOTH, expand=True, side=tk.TOP)

        columns = ("created_at", "scenario", "status", "targets", "run_id")
        self.tree = ttk.Treeview(
            self._table_frame,
            columns=columns,
            show="headings",
            selectmode="browse",
            height=10,
        )

        self.tree.heading("created_at", text="Дата и время", anchor=tk.W)
        self.tree.heading("scenario", text="Сценарий", anchor=tk.W)
        self.tree.heading("status", text="Статус", anchor=tk.W)
        self.tree.heading("targets", text="Телефоны", anchor=tk.CENTER)
        self.tree.heading("run_id", text="ID запуска", anchor=tk.W)

        self.tree.column("created_at", width=170, minwidth=140, stretch=False, anchor=tk.W)
        self.tree.column("scenario", width=180, minwidth=130, stretch=True, anchor=tk.W)
        self.tree.column("status", width=140, minwidth=110, stretch=False, anchor=tk.W)
        self.tree.column("targets", width=110, minwidth=80, stretch=False, anchor=tk.CENTER)
        self.tree.column("run_id", width=190, minwidth=120, stretch=True, anchor=tk.W)
        for status, color in STATUS_COLORS.items():
            self.tree.tag_configure(status, foreground=color)

        self._scrollbar = ttk.Scrollbar(
            self._table_frame,
            orient=tk.VERTICAL,
            command=self.tree.yview,
        )
        self.tree.configure(yscrollcommand=self._scrollbar.set)

        self.tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        self._scrollbar.pack(side=tk.RIGHT, fill=tk.Y)

        # Плашка пустого состояния
        self._empty_label = ttk.Label(
            self._table_frame,
            text="История запусков пуста.\nЗапустите сценарий во вкладке «Скрипты» для сохранения отчётов.",
            font=theme.BODY_FONT,
            style="Status.TLabel",
            justify=tk.CENTER,
        )

        # Нижняя панель с кнопкой «Загрузить ещё» и подсказкой
        self._bottom_bar = ttk.Frame(self, padding="8 6 8 8")
        self._bottom_bar.pack(fill=tk.X, side=tk.BOTTOM)

        self._hint_label = ttk.Label(
            self._bottom_bar,
            text="Enter или двойной клик открывает выбранный отчёт",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
        )
        self._hint_label.pack(side=tk.LEFT, padx=(4, 0))

        self._btn_load_more = ttk.Button(
            self._bottom_bar,
            text="Загрузить ещё…",
            style="Quiet.TButton",
            command=self._handle_load_more,
        )

    def _bind_events(self) -> None:
        """Привязывает события мыши и клавиатуры."""
        self.tree.bind("<Double-1>", self._on_tree_double_click)
        self.tree.bind("<Return>", self._on_tree_return)
        self.tree.bind("<<TreeviewSelect>>", self._on_tree_select)

    def _on_tree_double_click(self, event: tk.Event) -> str | None:
        """Открывает отчёт по строке под указателем."""
        if self.tree.identify_region(event.x, event.y) not in {"tree", "cell"}:
            return None
        run_id = self.tree.identify_row(event.y)
        if run_id and self.select_run(run_id):
            self.open_selected_run()
            return "break"
        return None

    def _on_tree_return(self, _event: tk.Event | None = None) -> str:
        """Обрабатывает нажатие клавиши Enter на строке таблицы."""
        self.open_selected_run()
        return "break"

    def _on_tree_select(self, _event: tk.Event | None = None) -> None:
        """Обновляет состояние кнопки открытия отчёта при смене выделения."""
        selected_id = self.get_selected_run_id()
        self._btn_export.configure(state="normal" if selected_id else "disabled")
        if selected_id:
            self._btn_open.configure(state="normal")
        else:
            self._btn_open.configure(state="disabled")

    def _export_selected(self) -> None:
        run_id = self.get_selected_run_id()
        if run_id and self.on_export:
            self.on_export(run_id)

    # -------------------------------------------------------------------------
    # Синхронизация данных и отрисовка
    # -------------------------------------------------------------------------

    def _render_view(self) -> None:
        """Отрисовывает элементы таблицы с сохранением выделения."""
        # Запоминаем текущий выбранный run_id перед перерисовкой
        previously_selected = self.get_selected_run_id()

        # Очищаем дерево
        for item_id in self.tree.get_children():
            self.tree.delete(item_id)

        # Если отображается ошибка
        if self._last_error is not None:
            self._error_frame.pack(fill=tk.X, side=tk.TOP, pady=(0, 4))
            self._lbl_error.configure(text=f"⚠ Ошибка чтения журнала: {self._last_error}")
        else:
            self._error_frame.pack_forget()

        # Отображение пустого состояния или списка
        if not self._runs and self._last_error is None:
            self.tree.pack_forget()
            self._scrollbar.pack_forget()
            self._empty_label.pack(fill=tk.BOTH, expand=True, pady=40)
            self._lbl_count.configure(text="Всего: 0")
        else:
            self._empty_label.pack_forget()
            self.tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
            self._scrollbar.pack(side=tk.RIGHT, fill=tk.Y)
            self._lbl_count.configure(text=f"Всего: {len(self._runs)}")

            for run in self._runs:
                run_id = str(run.get("run_id", ""))
                created_at = run.get("created_at")
                scenario_raw = str(run.get("scenario", ""))
                scenario_title = SCENARIO_NAMES.get(scenario_raw, scenario_raw or "—")
                status_raw = str(run.get("status", "")).lower()
                status_title = STATUS_NAMES.get(status_raw, status_raw or "—")
                target_count = run.get("target_count", 0)
                targets_text = _plural_devices(int(target_count))

                # Если это повторный запуск (есть parent_run_id), помечаем в названии
                if run.get("parent_run_id"):
                    scenario_title = f"{scenario_title} (повтор)"

                self.tree.insert(
                    "",
                    tk.END,
                    iid=run_id,
                    tags=(status_raw,) if status_raw in STATUS_COLORS else (),
                    values=(
                        _format_local_time(created_at),
                        scenario_title,
                        status_title,
                        targets_text,
                        run_id,
                    ),
                )

        # Восстановление выделения по run_id, если запись ещё видна
        if previously_selected and previously_selected in self._runs_by_id:
            try:
                self.tree.selection_set(previously_selected)
                self.tree.focus(previously_selected)
                self.tree.see(previously_selected)
            except Exception:
                pass

        # Кнопка «Загрузить ещё»
        if self._has_more:
            self._btn_load_more.pack(side=tk.RIGHT, padx=(0, 4))
            self._btn_load_more.configure(state="normal")
        else:
            self._btn_load_more.pack_forget()

        self._on_tree_select()

    def _handle_refresh(self) -> None:
        """Обрабатывает нажатие кнопки обновления."""
        if self.on_refresh:
            self.on_refresh()

    def _handle_load_more(self) -> None:
        """Обрабатывает нажатие кнопки догрузки страниц."""
        if self.on_load_more and self._has_more:
            self.on_load_more()

    # -------------------------------------------------------------------------
    # Публичный контракт
    # -------------------------------------------------------------------------

    def set_runs(self, rows: Sequence[Mapping[str, Any]], *, has_more: bool = False) -> None:
        """Обновляет список запусков.

        Сортирует записи так, чтобы новые запуски (наибольший created_at)
        отображались первыми.
        """
        self._last_error = None
        self._has_more = bool(has_more)

        normalized: list[dict[str, Any]] = [dict(r) for r in rows]

        # Гарантируем сортировку: новые запуски первыми
        normalized.sort(
            key=lambda item: (
                int(item.get("created_at") or 0),
                str(item.get("run_id") or ""),
            ),
            reverse=True,
        )

        self._runs = normalized
        self._runs_by_id = {str(r.get("run_id", "")): r for r in normalized}

        self._render_view()

    def set_error(self, message: str) -> None:
        """Отображает ошибку чтения журнала."""
        self._last_error = str(message)
        self._render_view()

    def get_selected_run_id(self) -> str | None:
        """Возвращает run_id текущей выбранной строки или None."""
        selection = self.tree.selection()
        if not selection:
            return None
        return str(selection[0])

    def select_run(self, run_id: str) -> bool:
        """Программно выбирает строку с указанным run_id."""
        if run_id in self._runs_by_id and self.tree.exists(run_id):
            self.tree.selection_set(run_id)
            self.tree.focus(run_id)
            self.tree.see(run_id)
            self._on_tree_select()
            return True
        return False

    def open_selected_run(self) -> None:
        """Открывает отчёт выбранного запуска, вызывая on_open(run_id)."""
        selected_id = self.get_selected_run_id()
        if selected_id and self.on_open:
            self.on_open(selected_id)

    def is_empty_state_visible(self) -> bool:
        """Возвращает True, если отображается плашка пустого состояния."""
        return self._empty_label.winfo_manager() == "pack"

    def is_error_visible(self) -> bool:
        """Возвращает True, если плашка ошибки видна."""
        return self._last_error is not None and self._error_frame.winfo_manager() == "pack"

    def get_error_message(self) -> str:
        """Возвращает текущее сообщение об ошибке."""
        return self._last_error or ""

    def is_load_more_visible(self) -> bool:
        """Возвращает True, если кнопка «Ещё» отображается."""
        return self._btn_load_more.winfo_manager() == "pack"

    def get_displayed_runs(self) -> list[dict[str, Any]]:
        """Возвращает копию текущего списка отображаемых запусков."""
        return [dict(r) for r in self._runs]


# -----------------------------------------------------------------------------
# Демонстрационный стенд
# -----------------------------------------------------------------------------

def _run_demo() -> None:
    """Запускает демонстрационное окно истории запусков."""
    root = tk.Tk()
    root.title("DroidHub Desktop · История запусков (Демо)")
    root.geometry("820x520")
    theme.install(root)

    demo_data = [
        {
            "run_id": "run-003",
            "scenario": "readiness",
            "status": "partial",
            "created_at": int(datetime.now().timestamp() * 1000) - 60000,
            "parent_run_id": None,
            "target_count": 3,
        },
        {
            "run_id": "run-002",
            "scenario": "readiness",
            "status": "succeeded",
            "created_at": int(datetime.now().timestamp() * 1000) - 300000,
            "parent_run_id": "run-001",
            "target_count": 1,
        },
        {
            "run_id": "run-001",
            "scenario": "smoke",
            "status": "failed",
            "created_at": int(datetime.now().timestamp() * 1000) - 1200000,
            "parent_run_id": None,
            "target_count": 2,
        },
    ]

    def on_open(run_id: str) -> None:
        print(f"[Демо] Открытие отчёта для: {run_id}")

    def on_refresh() -> None:
        print("[Демо] Обновление истории")
        view.set_runs(demo_data, has_more=True)

    def on_load_more() -> None:
        print("[Демо] Загрузка следующей страницы")
        older = list(demo_data)
        older.append({
            "run_id": "run-000",
            "scenario": "readiness",
            "status": "succeeded",
            "created_at": int(datetime.now().timestamp() * 1000) - 86400000,
            "parent_run_id": None,
            "target_count": 4,
        })
        view.set_runs(older, has_more=False)

    view = RunHistoryView(
        root,
        on_open=on_open,
        on_refresh=on_refresh,
        on_load_more=on_load_more,
    )
    view.pack(fill=tk.BOTH, expand=True)
    view.set_runs(demo_data, has_more=True)

    root.mainloop()


if __name__ == "__main__":
    _run_demo()
