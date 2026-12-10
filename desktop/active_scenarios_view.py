"""Scripts landing page for running, queued and unfinished scenarios."""

from datetime import datetime, timezone
import tkinter as tk
from tkinter import ttk

from desktop import scrolling, theme
from desktop.active_scenarios import ActiveScenario, ScenarioActivity
from desktop.run_history_view import SCENARIO_NAMES


_STATUS = {
    'running': ('Выполняется', theme.INFO),
    'queued': ('В очереди', theme.MUTED),
    'waiting': ('Ожидает запуска', theme.MUTED),
    'waiting_day': ('Пауза до следующего дня', theme.MUTED),
    'paused': ('План на паузе', theme.WARNING),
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


def _is_auto_due(value: str) -> bool:
    if not value:
        return False
    try:
        target = datetime.fromisoformat(value)
    except ValueError:
        return False
    if target.tzinfo is None:
        target = target.replace(tzinfo=timezone.utc)
    return datetime.now(timezone.utc) >= target.astimezone(timezone.utc)


class ActiveScenariosView(ttk.Frame):
    def __init__(
        self,
        parent,
        *,
        on_open,
        on_catalog,
        on_refresh,
        on_run_plan_now=None,
        on_toggle_plan_pause=None,
        on_cancel_plan=None,
    ):
        super().__init__(parent, padding=(12, 12))
        self._on_open = on_open
        self._on_run_plan_now = on_run_plan_now
        self._on_toggle_plan_pause = on_toggle_plan_pause
        self._on_cancel_plan = on_cancel_plan
        self._rows: dict[str, ActiveScenario] = {}
        self._names: dict[str, str] = {}
        self._auto_blockers: dict[str, str] = {}
        self._activity = None

        toolbar = ttk.Frame(self)
        toolbar.pack(fill=tk.X, pady=(0, 12))
        ttk.Label(toolbar, text='Активные сценарии', style='Title.TLabel').pack(side=tk.LEFT)
        ttk.Button(toolbar, text='Каталог сценариев', command=on_catalog, style='Primary.TButton').pack(side=tk.RIGHT)
        ttk.Button(toolbar, text='Обновить', command=on_refresh, style='Quiet.TButton').pack(side=tk.RIGHT, padx=(0, 8))

        table = ttk.Frame(self, style='Panel.TFrame', padding=10)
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
        self.tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrolling.attach_scrollbar(self.tree)
        self._empty = ttk.Label(table, text='Загрузка сценариев…', style='Status.Surface.TLabel')
        self._empty.place(relx=.5, rely=.46, anchor=tk.CENTER)

        footer = ttk.Frame(self)
        footer.pack(fill=tk.X, pady=(10, 0))
        self._open = ttk.Button(footer, text='Открыть отчёт', style='Primary.TButton', command=self.open_selected)
        self._open.pack(side=tk.RIGHT)
        self._cancel_plan_btn = ttk.Button(footer, text='Завершить план', style='Danger.TButton', command=self._cancel_plan_clicked)
        if self._on_cancel_plan is not None:
            self._cancel_plan_btn.pack(side=tk.RIGHT, padx=(0, 6))
        self._pause_btn = ttk.Button(footer, text='Пауза', style='TButton', command=self._toggle_pause_clicked)
        if self._on_toggle_plan_pause is not None:
            self._pause_btn.pack(side=tk.RIGHT, padx=(0, 6))
        self._run_now_btn = ttk.Button(footer, text='Запустить день', style='TButton', command=self._run_plan_now_clicked)
        if self._on_run_plan_now is not None:
            self._run_now_btn.pack(side=tk.RIGHT, padx=(0, 6))
        self._details = ttk.Label(footer, style='Status.TLabel', wraplength=540)
        self._details.pack(side=tk.LEFT, fill=tk.X, expand=True)
        self._warning = ttk.Label(self, style='Danger.TLabel', wraplength=680)
        self._warning.pack(fill=tk.X)
        self.tree.bind('<<TreeviewSelect>>', self._sync_selection)
        self.tree.bind('<Double-1>', self._open_clicked)
        self.tree.bind('<Return>', lambda _event: self.open_selected())
        self._sync_selection()

    def set_activity(
        self,
        activity: ScenarioActivity,
        names: dict[str, str],
        auto_blockers: dict[str, str] | None = None,
    ) -> None:
        self.set_error(activity.warning)
        blockers = {k: v for k, v in (auto_blockers or {}).items() if v}
        if activity == self._activity and names == self._names:
            if blockers != self._auto_blockers:
                self._auto_blockers = blockers
                self._sync_selection()
            return
        self._activity, self._names, self._auto_blockers = activity, names, blockers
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

    @staticmethod
    def _plan_account_id(row: ActiveScenario | None) -> str | None:
        if row is None or row.target_days is None:
            return None
        if row.account_entry_id:
            return row.account_entry_id
        if row.key.startswith('plan:'):
            return row.key.removeprefix('plan:')
        return None

    def _sync_selection(self, _event=None) -> None:
        row = self._selected()
        self._open.configure(state='normal' if row and row.run_id else 'disabled')
        is_plan = self._plan_account_id(row) is not None
        self._run_now_btn.configure(
            state='normal' if is_plan and row and row.status not in {'running', 'queued'} else 'disabled'
        )
        self._pause_btn.configure(
            state='normal' if is_plan else 'disabled',
            text='Возобновить' if (row and row.paused) else 'Пауза',
        )
        self._cancel_plan_btn.configure(state='normal' if is_plan else 'disabled')
        text = ''
        if row:
            if row.target_days is not None:
                parts = []
                last = _time(row.last_session_at)
                if last:
                    parts.append(f'Последний завершённый сеанс · {last}')
                nxt = _time(row.next_session_at)
                if row.paused or row.status == 'paused':
                    parts.append('Автопродолжение на паузе.')
                elif row.auto_continue and nxt:
                    parts.append(f'Следующий сеанс авто · {nxt}')
                elif row.auto_continue:
                    parts.append('Автопродолжение включено.')
                elif row.status in {'waiting', 'waiting_day'}:
                    parts.append('Следующий сеанс запускается вручную.')
                if (
                    row.auto_continue
                    and not row.paused
                    and row.status not in {'paused', 'running', 'queued'}
                    and _is_auto_due(row.next_session_at)
                ):
                    reason = next(
                        (self._auto_blockers[serial].strip() for serial in row.devices if self._auto_blockers.get(serial, '').strip()),
                        '',
                    )
                    if reason:
                        parts.append(f'Автозапуск ждёт: {reason}')
                    elif row.status == 'attention':
                        parts.append('Требует внимания — откройте отчёт или нажмите «Запустить день».')
                text = '   '.join(parts)
            elif row.schedule_note:
                text = row.schedule_note
            elif row.created_at is not None:
                text = 'Создан · ' + datetime.fromtimestamp(row.created_at / 1000).strftime('%d.%m.%Y %H:%M')
        self._details.configure(text=text)

    def _run_plan_now_clicked(self) -> None:
        row = self._selected()
        account_id = self._plan_account_id(row)
        if row and account_id and self._on_run_plan_now is not None:
            self._on_run_plan_now(account_id, row)

    def _toggle_pause_clicked(self) -> None:
        row = self._selected()
        account_id = self._plan_account_id(row)
        if row and account_id and self._on_toggle_plan_pause is not None:
            self._on_toggle_plan_pause(account_id, row)

    def _cancel_plan_clicked(self) -> None:
        row = self._selected()
        account_id = self._plan_account_id(row)
        if row and account_id and self._on_cancel_plan is not None:
            self._on_cancel_plan(account_id, row)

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
