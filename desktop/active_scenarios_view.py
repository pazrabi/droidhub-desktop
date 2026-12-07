"""Scripts landing page for running, queued and unfinished scenarios."""

from datetime import datetime
import tkinter as tk
from tkinter import ttk

from desktop import theme
from desktop.active_scenarios import ActiveScenario, ScenarioActivity
from desktop.run_history_view import SCENARIO_NAMES


_STATUS = {
    'running': ('Выполняется', theme.INFO),
    'queued': ('В очереди', theme.MUTED),
    'waiting': ('Ожидает запуска', theme.MUTED),
    'waiting_day': ('Пауза до следующего дня', theme.MUTED),
    'attention': ('Требует внимания', theme.WARNING),
    'scheduled': ('По расписанию', theme.INFO),
    'scheduled_future': ('Ожидает даты начала', theme.MUTED),
    'scheduler_off': ('Планировщик остановлен', theme.MUTED),
}


def _time(value: str) -> str:
    try:
        return datetime.fromisoformat(value).astimezone().strftime('%d.%m.%Y %H:%M')
    except (TypeError, ValueError, OverflowError, OSError):
        return ''


class ActiveScenariosView(ttk.Frame):
    def __init__(self, parent, *, on_open, on_catalog, on_refresh):
        super().__init__(parent, padding=(12, 12))
        self._on_open = on_open
        self._rows: dict[str, ActiveScenario] = {}
        self._names: dict[str, str] = {}
        self._activity = None

        toolbar = ttk.Frame(self)
        toolbar.pack(fill=tk.X, pady=(0, 10))
        ttk.Label(toolbar, text='Активные сценарии', style='Header.TLabel', font=theme.BOLD_FONT).pack(side=tk.LEFT)
        ttk.Button(toolbar, text='Каталог сценариев', command=on_catalog, style='Primary.TButton').pack(side=tk.RIGHT)
        ttk.Button(toolbar, text='Обновить', command=on_refresh, style='Quiet.TButton').pack(side=tk.RIGHT, padx=8)

        table = ttk.Frame(self)
        table.pack(fill=tk.BOTH, expand=True)
        columns = ('scenario', 'devices', 'status', 'progress')
        self.tree = ttk.Treeview(table, columns=columns, show='headings', selectmode='browse')
        for column, title, width, minimum in zip(
            columns, ('Сценарий', 'Телефоны', 'Состояние', 'Прогресс'), (250, 195, 190, 145), (150, 100, 145, 105),
        ):
            self.tree.heading(column, text=title)
            self.tree.column(column, width=width, minwidth=minimum, anchor=tk.W)
        for status, (_, color) in _STATUS.items():
            self.tree.tag_configure(status, foreground=color)
        scroll = ttk.Scrollbar(table, orient=tk.VERTICAL, command=self.tree.yview)
        self.tree.configure(yscrollcommand=scroll.set)
        scroll.pack(side=tk.RIGHT, fill=tk.Y)
        self.tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        self._empty = ttk.Label(table, text='Загрузка сценариев…', style='Status.TLabel')
        self._empty.place(relx=.5, rely=.46, anchor=tk.CENTER)

        footer = ttk.Frame(self)
        footer.pack(fill=tk.X, pady=(8, 0))
        self._open = ttk.Button(footer, text='Открыть отчёт', command=self.open_selected)
        self._open.pack(side=tk.RIGHT)
        self._details = ttk.Label(footer, style='Status.TLabel', wraplength=600)
        self._details.pack(side=tk.LEFT, fill=tk.X, expand=True)
        self._warning = ttk.Label(self, style='Danger.TLabel', wraplength=680)
        self._warning.pack(fill=tk.X)
        self.tree.bind('<<TreeviewSelect>>', self._sync_selection)
        self.tree.bind('<Double-1>', self._open_clicked)
        self.tree.bind('<Return>', lambda _event: self.open_selected())
        self._sync_selection()

    def set_activity(self, activity: ScenarioActivity, names: dict[str, str]) -> None:
        self.set_error(activity.warning)
        if activity == self._activity and names == self._names:
            return
        self._activity, self._names = activity, names
        selected = self.tree.selection()
        self._rows = {row.key: row for row in activity.rows}
        self.tree.delete(*self.tree.get_children())
        for row in activity.rows:
            devices = [names.get(serial, serial) for serial in row.devices]
            phones = ', '.join(devices[:2])
            if len(devices) > 2:
                phones += f' +{len(devices) - 2}'
            progress = (f'{row.completed_days} из {row.target_days} дней' if row.target_days is not None
                        else row.schedule_period or f'{row.targets_finished} из {len(row.devices)} телеф.')
            self.tree.insert('', tk.END, iid=row.key, tags=(row.status,), values=(
                SCENARIO_NAMES.get(row.scenario, row.scenario), phones, _STATUS[row.status][0], progress,
            ))
        if activity.rows:
            self._empty.place_forget()
            if selected and selected[0] in self._rows:
                self.tree.selection_set(selected[0])
        else:
            message = 'Активных сценариев нет' if not activity.warning else 'Текущих запусков нет'
            self._empty.configure(text=message)
            self._empty.place(relx=.5, rely=.46, anchor=tk.CENTER)
        self._sync_selection()

    def set_error(self, message: str) -> None:
        self._warning.configure(text=message)
        if message and self._activity is None:
            self._empty.configure(text='Список недоступен')

    def _selected(self) -> ActiveScenario | None:
        selected = self.tree.selection()
        return self._rows.get(selected[0]) if selected else None

    def _sync_selection(self, _event=None) -> None:
        row = self._selected()
        self._open.configure(state='normal' if row and row.run_id else 'disabled')
        text = ''
        if row:
            if row.target_days is not None:
                last = _time(row.last_session_at)
                if last:
                    text = f'Последний завершённый сеанс · {last}'
                if row.status in {'waiting', 'waiting_day'}:
                    text = f'{text}   Следующий сеанс запускается вручную.'.strip()
            elif row.schedule_note:
                text = row.schedule_note
            elif row.created_at is not None:
                text = 'Создан · ' + datetime.fromtimestamp(row.created_at / 1000).strftime('%d.%m.%Y %H:%M')
        self._details.configure(text=text)

    def open_selected(self) -> str:
        row = self._selected()
        if row and row.run_id:
            self._on_open(row.run_id)
        return 'break'

    def _open_clicked(self, event):
        key = self.tree.identify_row(event.y)
        if key:
            self.tree.selection_set(key)
            return self.open_selected()
        return None
