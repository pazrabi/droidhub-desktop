"""Компонент «Скрипты» (ScriptsView) для запуска сценариев и разбора отчётов.

Реализован на базе Tkinter/ttk в теме DroidHub в соответствии со стратегией
docs/desktop-strategy.md. Включает карточку «Проверка готовности», выбор
порога заряда 0–100, обязательное подтверждение области перед запуском,
отображение хода выполнения, последнего успешного шага, причины сбоя,
адресного повтора при safe_retry и вывод частичного итога строго после
завершения всех целей.
"""

from __future__ import annotations

from dataclasses import dataclass
import tkinter as tk
from tkinter import ttk
from typing import Any, Callable, Mapping, Sequence

from desktop import theme
from desktop.package_check import APP_NOT_INSTALLED, STEP_INSTALLED_APP
from desktop.readiness_scenario import PHONE_DIAGNOSTICS, READINESS, USB_DIAGNOSTICS

from desktop.scenario_registry import SCENARIOS, Scenario

SCENARIO_LABELS = {scenario.id: scenario.title for scenario in SCENARIOS.values()}
_STEP_PROGRESS = {"succeeded": "готово", "failed": "сбой", "skipped": "пропущено"}

# Человекочитаемые названия шагов сценария готовности
STEP_LABELS: dict[str, str] = {
    "transport": "Транспорт USB",
    STEP_INSTALLED_APP: "Наличие приложения",
    "android_version": "Версия Android",
    "battery": "Батарея",
    "check_threshold": "Проверка порога заряда",
    "frame": "Проверка кадра",
    "boot": "Загрузка Android",
    "storage": "Хранилище",
    "memory": "Оперативная память",
    "network": "Сетевое состояние",
    "hardware": "Возможности по данным Android",
}

# Расшифровка стабильных кодов ошибок
ERROR_DESCRIPTIONS: dict[str, str] = {
    "USB_DISCONNECTED": "Кабель USB отключён",
    "USB_SESSION_CHANGED": "USB-подключение изменилось. Подтвердите цель заново.",
    APP_NOT_INSTALLED: "Приложение не установлено в основном профиле",
    "ADB_UNAUTHORIZED": "Устройство не авторизовано в ADB",
    "TIMEOUT": "Таймаут выполнения команды",
    "PROBE_FAILED": "Ошибка зонда проверки",
    "BATTERY_LOW": "Уровень заряда ниже установленного порога",
    "INVALID_FRAME": "Телефон вернул повреждённый кадр",
    "BOOT_INCOMPLETE": "Android ещё загружается",
    "BATTERY_UNHEALTHY": "Android сообщает о проблеме с батареей",
    "NO_DEFAULT_NETWORK": "На телефоне нет активной сети",
    "RUN_INTERRUPTED": "Предыдущий процесс завершился до окончания проверки",
}

_TERMINAL_TARGET_STATUSES = frozenset({"succeeded", "failed", "cancelled"})


@dataclass
class TargetRow:
    """Снимок целевого устройства для карточки проверки."""

    device_id: str
    name: str = ""
    model: str = ""
    battery: int | None = None
    status: str = "Готов · USB"

    @classmethod
    def from_raw(cls, item: Any) -> TargetRow:
        """Нормализует различные представления устройства (DeviceRow, dict, str)."""
        if isinstance(item, cls):
            return item
        if isinstance(item, str):
            return cls(device_id=item.strip(), name=item.strip())
        if isinstance(item, dict):
            dev_id = str(item.get("device_id") or item.get("id") or "")
            return cls(
                device_id=dev_id,
                name=str(item.get("name") or dev_id),
                model=str(item.get("model") or ""),
                battery=item.get("battery") if isinstance(item.get("battery"), int) else None,
                status=str(item.get("status") or "Готов · USB"),
            )
        if hasattr(item, "device_id"):
            dev_id = str(getattr(item, "device_id"))
            return cls(
                device_id=dev_id,
                name=str(getattr(item, "name", None) or dev_id),
                model=str(getattr(item, "model", None) or ""),
                battery=getattr(item, "battery", None),
                status=str(getattr(item, "status", "Готов · USB")),
            )
        raise TypeError(f"Неподдерживаемый тип описания цели: {type(item)!r}")


class ScriptsView(ttk.Frame):
    """Компонент запуска и отслеживания сценариев автоматизации.

    Контракт:
        ScriptsView(parent, *, on_start, on_cancel, on_retry)
        set_targets(rows)
        set_run(snapshot)
    """

    def __init__(
        self,
        parent: tk.Misc,
        *,
        on_start: Callable[[list[str], int], None] | None = None,
        on_start_diagnostics: Callable[[list[str], bool], None] | None = None,
        on_start_phone_diagnostics: Callable[[list[str]], None] | None = None,
        on_start_scenario: Callable[..., None] | None = None,
        on_choose_targets: Callable[[], None] | None = None,
        on_confirm_scope: Callable[[list[str]], str | None] | None = None,
        on_cancel: Callable[[], None] | None = None,
        on_retry: Callable[[str], None] | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(parent, **kwargs)
        self.on_start = on_start
        self.on_start_diagnostics = on_start_diagnostics
        self.on_start_phone_diagnostics = on_start_phone_diagnostics
        self.on_start_scenario = on_start_scenario
        self._custom_params: dict[str, tk.Variable] = {}
        self._custom_controls: list[ttk.Widget] = []
        self.on_choose_targets = on_choose_targets
        self.on_confirm_scope = on_confirm_scope
        self.on_cancel = on_cancel
        self.on_retry = on_retry

        # Внутреннее состояние
        self._targets: list[TargetRow] = []
        self._targets_by_id: dict[str, TargetRow] = {}
        self._excluded_targets: list[dict[str, Any]] = []
        self._current_run: dict[str, Any] | None = None
        self._launch_pending = False

        # Переменные формы
        self._battery_threshold_var = tk.IntVar(master=self, value=20)
        self._scenario_var = tk.StringVar(master=self, value=SCENARIO_LABELS[READINESS])
        self._check_frame_var = tk.BooleanVar(master=self, value=False)
        self._scope_confirmed_var = tk.BooleanVar(master=self, value=False)

        # Виджеты повтора для отдельных телефонов: device_id -> Button
        self._retry_buttons: dict[str, ttk.Button] = {}

        self._create_widgets()
        self._update_scenario_options()
        self._update_readiness_card()
        self._update_run_card()

    # -------------------------------------------------------------------------
    # Построение интерфейса
    # -------------------------------------------------------------------------

    def _create_widgets(self) -> None:
        # Корневой контейнер с прокруткой для надежного отображения на любых экранах
        self._canvas = tk.Canvas(self, background=theme.BACKGROUND, highlightthickness=0)
        self._scrollbar = ttk.Scrollbar(self, orient=tk.VERTICAL, command=self._canvas.yview)
        self._content = ttk.Frame(self._canvas)

        self._content.bind(
            "<Configure>",
            lambda e: self._canvas.configure(scrollregion=self._canvas.bbox("all")),
        )
        self._window_id = self._canvas.create_window((0, 0), window=self._content, anchor=tk.NW)
        self._canvas.bind(
            "<Configure>",
            lambda e: self._canvas.itemconfig(self._window_id, width=e.width),
        )
        self._canvas.configure(yscrollcommand=self._scrollbar.set)

        self._canvas.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        self._scrollbar.pack(side=tk.RIGHT, fill=tk.Y)

        # 1. Первая карточка «Проверка готовности»
        self._build_readiness_card()

        # Разделитель
        sep = ttk.Separator(self._content, orient=tk.HORIZONTAL)
        sep.pack(fill=tk.X, padx=16, pady=12)

        # 2. Вторая карточка «Ход и отчёт выполнения»
        self._build_run_card()

    def _build_readiness_card(self) -> None:
        """Создает первую карточку: Проверка готовности."""
        self._card_readiness = ttk.LabelFrame(
            self._content,
            text=" Запуск сценария " if self.on_start_diagnostics else " Проверка готовности ",
            padding="14 12 14 14",
        )
        self._card_readiness.pack(fill=tk.X, padx=16, pady=(12, 6))

        # Верхняя информационная полоса
        header_bar = ttk.Frame(self._card_readiness)
        header_bar.pack(fill=tk.X, pady=(0, 10))

        self._lbl_scenario_description = ttk.Label(
            header_bar,
            text="Сценарий проверки связи, версии ОС и заряда",
            font=theme.BOLD_FONT,
            style="Header.TLabel",
        )
        self._lbl_scenario_description.pack(side=tk.LEFT)

        self._scenario_picker = None
        if self.on_start_diagnostics or self.on_start_phone_diagnostics or self.on_start_scenario:
            scenario_line = ttk.Frame(self._card_readiness)
            scenario_line.pack(fill=tk.X, pady=(0, 8))
            ttk.Label(scenario_line, text="Сценарий").pack(side=tk.LEFT, padx=(0, 8))
            choices = [READINESS]
            if self.on_start_phone_diagnostics:
                choices.insert(0, PHONE_DIAGNOSTICS)
            if self.on_start_diagnostics:
                choices.append(USB_DIAGNOSTICS)
            if self.on_start_scenario:
                choices.extend(key for key in SCENARIOS if key not in choices)
            self._scenario_picker = ttk.Combobox(
                scenario_line, textvariable=self._scenario_var,
                values=tuple(SCENARIO_LABELS[key] for key in choices), state="readonly", width=24,
            )
            self._scenario_picker.pack(side=tk.LEFT)
            self._scenario_picker.bind("<<ComboboxSelected>>", self._on_scenario_changed)

        # Область точного списка выбранных устройств
        targets_header = ttk.Frame(self._card_readiness)
        targets_header.pack(fill=tk.X, pady=(0, 4))
        ttk.Label(
            targets_header,
            text="Выбранные телефоны",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
        ).pack(side=tk.LEFT)
        if self.on_choose_targets:
            ttk.Button(targets_header, text="Выбрать телефоны…", command=self.on_choose_targets).pack(side=tk.RIGHT)

        # Таблица выбранных телефонов
        self._targets_table_frame = ttk.Frame(self._card_readiness)
        self._targets_table_frame.pack(fill=tk.X, pady=(0, 10))

        self._targets_tree = ttk.Treeview(
            self._targets_table_frame,
            columns=("device", "model", "battery", "status"),
            show="headings",
            height=3,
            selectmode="none",
        )
        self._targets_tree.heading("device", text="Устройство / ID", anchor=tk.W)
        self._targets_tree.heading("model", text="Модель", anchor=tk.W)
        self._targets_tree.heading("battery", text="Заряд", anchor=tk.CENTER)
        self._targets_tree.heading("status", text="Связь и готовность", anchor=tk.W)

        self._targets_tree.column("device", width=220, minwidth=140, anchor=tk.W)
        self._targets_tree.column("model", width=140, minwidth=100, anchor=tk.W)
        self._targets_tree.column("battery", width=80, minwidth=60, anchor=tk.CENTER)
        self._targets_tree.column("status", width=180, minwidth=120, anchor=tk.W)
        target_scroll = ttk.Scrollbar(
            self._targets_table_frame, orient=tk.VERTICAL, command=self._targets_tree.yview,
        )
        target_scroll.pack(side=tk.RIGHT, fill=tk.Y)
        self._targets_tree.configure(yscrollcommand=target_scroll.set)
        self._targets_tree.pack(side=tk.LEFT, fill=tk.X, expand=True)

        self._lbl_empty_targets = ttk.Label(
            self._card_readiness,
            text="⚠ В «Парке» не выбрано ни одного телефона. Выберите устройства для запуска.",
            style="Warning.TLabel",
        )

        # Сводка и список исключённых устройств
        self._lbl_targets_summary = ttk.Label(
            self._card_readiness,
            text="",
            font=theme.SMALL_FONT,
            style="Status.TLabel",
        )

        self._excluded_frame = ttk.LabelFrame(
            self._card_readiness,
            text="Исключённые устройства (не войдут в запуск)",
            padding="6 4 6 6",
        )
        self._excluded_tree = ttk.Treeview(
            self._excluded_frame,
            columns=("device", "reason"),
            show="headings",
            height=2,
            selectmode="none",
        )
        self._excluded_tree.heading("device", text="Устройство / ID", anchor=tk.W)
        self._excluded_tree.heading("reason", text="Причина исключения", anchor=tk.W)
        self._excluded_tree.column("device", width=200, minwidth=130, anchor=tk.W)
        self._excluded_tree.column("reason", width=300, minwidth=180, anchor=tk.W)
        excluded_scroll = ttk.Scrollbar(
            self._excluded_frame, orient=tk.VERTICAL, command=self._excluded_tree.yview,
        )
        excluded_scroll.pack(side=tk.RIGHT, fill=tk.Y)
        self._excluded_tree.configure(yscrollcommand=excluded_scroll.set)
        self._excluded_tree.pack(side=tk.LEFT, fill=tk.X, expand=True)

        # Панель настройки порога заряда (0–100)
        param_box = ttk.Frame(self._card_readiness, padding="4 6 4 6")
        param_box.pack(fill=tk.X, pady=(4, 8))
        self._custom_options = ttk.Frame(param_box)
        self._battery_options = ttk.Frame(param_box)
        self._battery_options.pack(fill=tk.X)
        self._frame_option = ttk.Checkbutton(
            param_box, text="Проверить получение кадра", variable=self._check_frame_var,
            command=self._invalidate_confirmation,
        )

        lbl_threshold = ttk.Label(
            self._battery_options,
            text="Порог заряда (0–100%):",
            font=theme.BOLD_FONT,
            style="Header.TLabel",
        )
        lbl_threshold.pack(side=tk.LEFT, padx=(0, 10))

        self._scale_battery = ttk.Scale(
            self._battery_options,
            from_=0,
            to=100,
            orient=tk.HORIZONTAL,
            variable=self._battery_threshold_var,
            command=self._on_scale_change,
        )
        self._scale_battery.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=(0, 10))

        self._lbl_battery_val = ttk.Label(
            self._battery_options,
            text="20%",
            font=theme.BOLD_FONT,
            width=5,
            anchor=tk.W,
        )
        self._lbl_battery_val.pack(side=tk.LEFT)

        # Панель подтверждения области и запуска
        confirm_box = ttk.Frame(self._card_readiness, padding="4 6 4 2")
        confirm_box.pack(fill=tk.X, pady=(6, 0))

        self._chk_confirm = ttk.Checkbutton(
            confirm_box,
            text="Подтверждаю область запуска (0 устройств)",
            variable=self._scope_confirmed_var,
            command=self._on_confirm_toggled,
            style="TCheckbutton",
        )
        self._chk_confirm.pack(side=tk.LEFT, padx=(0, 14))

        self._lbl_confirm_warning = ttk.Label(
            confirm_box,
            text="",
            style="Warning.TLabel",
            font=theme.SMALL_FONT,
        )
        self._lbl_confirm_warning.pack(side=tk.LEFT, fill=tk.X, expand=True)

        self._btn_start = ttk.Button(
            confirm_box,
            text="Запустить проверку",
            style="Primary.TButton",
            command=self.start_run,
        )
        self._btn_start.pack(side=tk.RIGHT, padx=(8, 0))

        self._btn_cancel = ttk.Button(
            confirm_box,
            text="⏹ Отмена",
            style="Danger.TButton",
            command=self.cancel_run,
            state="disabled",
        )
        self._btn_cancel.pack(side=tk.RIGHT)

    def _build_run_card(self) -> None:
        """Создает вторую карточку: Ход выполнения, отчёт и частичный итог."""
        self._card_run = ttk.LabelFrame(
            self._content,
            text=" Выполнение и отчёт ",
            padding="14 12 14 14",
        )
        self._card_run.pack(fill=tk.BOTH, expand=True, padx=16, pady=(6, 16))

        # Верхняя статусная панель выполнения
        self._run_header_bar = ttk.Frame(self._card_run)
        self._run_header_bar.pack(fill=tk.X, pady=(0, 8))

        self._lbl_run_status = ttk.Label(
            self._run_header_bar,
            text="Запуск не активен. Ожидание старта.",
            font=theme.BOLD_FONT,
            style="Status.TLabel",
        )
        self._lbl_run_status.pack(side=tk.LEFT)

        self._lbl_run_id = ttk.Label(
            self._run_header_bar,
            text="",
            font=theme.MONO_FONT,
            style="Status.TLabel",
        )
        self._lbl_run_id.pack(side=tk.RIGHT)

        self._lbl_run_exclusions = ttk.Label(
            self._card_run, style="Warning.TLabel", justify=tk.LEFT, wraplength=760,
        )

        # Рамка частичного итога (выводится ТОЛЬКО после завершения всех целей)
        self._partial_summary_frame = ttk.Frame(
            self._card_run,
            padding="10 8 10 8",
        )
        self._lbl_partial_summary = ttk.Label(
            self._partial_summary_frame,
            text="",
            font=theme.BOLD_FONT,
            style="Warning.TLabel",
            wraplength=760,
        )
        self._lbl_partial_summary.pack(fill=tk.X)

        # Контейнер для строк отчёта по устройствам
        self._targets_report_container = ttk.Frame(self._card_run)
        self._targets_report_container.pack(fill=tk.BOTH, expand=True, pady=(4, 0))

    # -------------------------------------------------------------------------
    # Синхронизация и обновление состояния UI
    # -------------------------------------------------------------------------

    def _on_scale_change(self, value: Any) -> None:
        """Синхронизирует метку процентов при перемещении слайдера."""
        try:
            val = int(float(value))
        except (ValueError, TypeError):
            val = 20
        self._lbl_battery_val.configure(text=f"{val}%")

    def _on_confirm_toggled(self) -> None:
        """Реагирует на изменение флага подтверждения оператором."""
        self.confirm_scope(self._scope_confirmed_var.get())

    def select_scenario(self, scenario: str) -> None:
        label = SCENARIO_LABELS[scenario]
        if self._scenario_var.get() != label:
            self._scenario_var.set(label)
            self._on_scenario_changed()

    def _on_scenario_changed(self, _event: tk.Event | None = None) -> None:
        self._update_scenario_options()
        self._invalidate_confirmation()

    def _invalidate_confirmation(self) -> None:
        self.confirm_scope(False)

    def _is_usb_diagnostics(self) -> bool:
        return self.on_start_diagnostics is not None and self._scenario_var.get() == SCENARIO_LABELS[USB_DIAGNOSTICS]

    def _is_phone_diagnostics(self) -> bool:
        return self.on_start_phone_diagnostics is not None and self._scenario_var.get() == SCENARIO_LABELS[PHONE_DIAGNOSTICS]

    def _custom_scenario(self) -> Scenario | None:
        label = self._scenario_var.get()
        if self.on_start_scenario is not None:
            return next(
                (item for item in SCENARIOS.values() if item.id != READINESS and item.title == label),
                None,
            )
        return None

    def _build_custom_options(self, scenario: Scenario) -> None:
        for name, parameter in scenario.parameters.items():
            row = ttk.Frame(self._custom_options)
            row.pack(fill=tk.X)
            label = parameter.label or name
            if isinstance(parameter.default, bool):
                variable = tk.BooleanVar(master=row, value=parameter.default)
                control = ttk.Checkbutton(row, text=label, variable=variable)
            else:
                variable = tk.StringVar(master=row, value=str(parameter.default))
                ttk.Label(row, text=label).pack(side=tk.LEFT, padx=(0, 8))
                control = ttk.Entry(row, textvariable=variable)
            variable.trace_add("write", lambda *_: self._invalidate_confirmation())
            control.pack(side=tk.LEFT)
            self._custom_params[name] = variable
            self._custom_controls.append(control)
        self._custom_options.pack(fill=tk.X)

    def _update_scenario_options(self) -> None:
        self._custom_options.pack_forget()
        self._custom_params.clear()
        self._custom_controls.clear()
        for child in self._custom_options.winfo_children():
            child.destroy()
        if self._is_phone_diagnostics():
            self._battery_options.pack_forget()
            self._frame_option.pack_forget()
            description = "USB, Android, кадр экрана, батарея, память, хранилище и сеть"
        elif self._is_usb_diagnostics():
            self._battery_options.pack_forget()
            self._frame_option.pack(anchor=tk.W)
            description = "Связь USB, версия Android, заряд и опциональная проверка кадра"
        elif (custom := self._custom_scenario()) is not None:
            self._frame_option.pack_forget()
            self._battery_options.pack_forget()
            self._build_custom_options(custom)
            description = custom.catalog_description or custom.title
        else:
            self._frame_option.pack_forget()
            self._battery_options.pack(fill=tk.X)
            description = "Сценарий проверки связи, версии ОС и заряда"
        self._lbl_scenario_description.configure(text=description)

    def _update_start_button_state(self) -> None:
        """Активирует или блокирует кнопку запуска в зависимости от подтверждения."""
        is_running = self._launch_pending or self._is_active_run()
        has_targets = len(self._targets) > 0
        confirmed = self._scope_confirmed_var.get()
        if self._scenario_picker is not None:
            self._scenario_picker.configure(state="disabled" if is_running else "readonly")
        self._frame_option.configure(state="disabled" if is_running else "normal")
        for control in self._custom_controls:
            control.configure(state="disabled" if is_running else "normal")

        if is_running:
            self._btn_start.configure(state="disabled")
            self._chk_confirm.configure(state="disabled")
            self._scale_battery.configure(state="disabled")
        else:
            self._chk_confirm.configure(state="normal")
            self._scale_battery.configure(state="normal")
            if has_targets and confirmed:
                self._btn_start.configure(state="normal")
            else:
                self._btn_start.configure(state="disabled")

    def _is_active_run(self) -> bool:
        """Проверяет, выполняется ли сценарий в текущий момент."""
        if not self._current_run:
            return False
        status = str(self._current_run.get("status", "")).lower()
        if status in ("queued", "running"):
            return True
        targets = self._current_run.get("targets", [])
        if targets:
            all_terminal = all(
                str(t.get("status", "")).lower() in _TERMINAL_TARGET_STATUSES
                for t in targets
            )
            return not all_terminal
        return False

    def _update_readiness_card(self) -> None:
        """Перерисовывает таблицу целей первой карточки и список исключений."""
        for item in self._targets_tree.get_children():
            self._targets_tree.delete(item)

        count = len(self._targets)
        count_ex = len(self._excluded_targets)

        if count == 0:
            self._targets_table_frame.pack_forget()
            self._lbl_empty_targets.pack(fill=tk.X, pady=(0, 6))
            self._chk_confirm.configure(text="Подтверждаю область запуска (0 устройств)")
        else:
            self._lbl_empty_targets.pack_forget()
            self._targets_table_frame.pack(fill=tk.X, pady=(0, 6))
            for row in self._targets:
                bat_str = f"{row.battery}%" if row.battery is not None else "—"
                name_display = f"{row.name} ({row.device_id})" if row.name and row.name != row.device_id else row.device_id
                self._targets_tree.insert(
                    "",
                    tk.END,
                    values=(name_display, row.model or "—", bat_str, row.status),
                )
            self._chk_confirm.configure(
                text=f"Подтверждаю область запуска ({count} {self._plural_devices(count)})"
            )

        # Отображение исключённых целей и причин перед запуском
        if count_ex > 0:
            self._lbl_targets_summary.configure(
                text=f"Пойдут: {count}   Исключены: {count_ex}"
            )
            self._lbl_targets_summary.pack(anchor=tk.W, pady=(0, 4))

            for item in self._excluded_tree.get_children():
                self._excluded_tree.delete(item)
            for ex in self._excluded_targets:
                name = ex.get("name") or ex.get("device_id") or "—"
                dev_id = ex.get("device_id")
                name_display = f"{name} ({dev_id})" if dev_id and name != dev_id else name
                reason = ex.get("reason") or "Исключено"
                self._excluded_tree.insert("", tk.END, values=(name_display, reason))
            self._excluded_frame.pack(fill=tk.X, pady=(0, 6))
        else:
            self._lbl_targets_summary.pack_forget()
            self._excluded_frame.pack_forget()

        self._lbl_battery_val.configure(text=f"{self.get_battery_threshold()}%")
        self._update_start_button_state()

    def _update_run_card(self) -> None:
        """Перерисовывает ход выполнения, отчёт по телефонам и частичный итог."""
        # Очищаем динамические строки устройств
        for child in self._targets_report_container.winfo_children():
            child.destroy()
        self._retry_buttons.clear()

        if not self._current_run:
            self._lbl_run_status.configure(
                text="Запуск не активен. Выберите цели и запустите проверку.",
                style="Status.TLabel",
            )
            self._lbl_run_id.configure(text="")
            self._lbl_run_exclusions.pack_forget()
            self._partial_summary_frame.pack_forget()
            self._btn_cancel.configure(state="disabled")
            self._update_start_button_state()
            return

        run_status = str(self._current_run.get("status", "queued")).lower()
        run_id = str(self._current_run.get("run_id", ""))
        targets = self._current_run.get("targets", [])

        plan = self._current_run.get("execution_plan")
        if run_id:
            scenario_label = SCENARIO_LABELS.get(self._current_run.get("scenario"), "")
            run_label = f"{scenario_label} · ID: {run_id[:12]}…" if scenario_label else f"ID: {run_id[:12]}…"
            if plan is not None:
                run_label += f" · {plan['route'].upper()}"
            self._lbl_run_id.configure(text=run_label)
        else:
            self._lbl_run_id.configure(text="")

        if plan and plan["excluded"]:
            reasons = "\n".join(f"{row['device_id']} — {row['reason']}" for row in plan["excluded"])
            self._lbl_run_exclusions.configure(text=f"Исключено до запуска\n{reasons}")
            self._lbl_run_exclusions.pack(fill=tk.X, pady=(0, 6), before=self._targets_report_container)
        else:
            self._lbl_run_exclusions.pack_forget()

        # Проверяем завершённость ВСЕХ целей
        all_terminal = bool(
            targets and all(
                str(t.get("status", "")).lower() in _TERMINAL_TARGET_STATUSES
                for t in targets
            )
        )
        is_active = (run_status in ("queued", "running")) and not all_terminal

        # Кнопка отмены активна только во время работы
        if is_active:
            self._btn_cancel.configure(state="normal")
            self._lbl_run_status.configure(
                text="● Выполняется проверка устройств…",
                style="Header.TLabel",
            )
        else:
            self._btn_cancel.configure(state="disabled")

        # ЧАСТИЧНЫЙ ИТОГ: выводится ТОЛЬКО ПОСЛЕ ЗАВЕРШЕНИЯ ВСЕХ ЦЕЛЕЙ!
        if is_active or not all_terminal:
            self._partial_summary_frame.pack_forget()
        else:
            self._render_terminal_summary(run_status, targets)

        # Отрисовываем отчёт по каждому телефону
        for target in targets:
            self._render_target_row(target, is_active)

        self._update_start_button_state()

    def _render_terminal_summary(self, run_status: str, targets: list[dict[str, Any]]) -> None:
        """Формирует и отображает блок итога после завершения всех целей."""
        succeeded_count = sum(1 for t in targets if str(t.get("status", "")).lower() == "succeeded")
        failed_count = sum(1 for t in targets if str(t.get("status", "")).lower() == "failed")
        cancelled_count = sum(1 for t in targets if str(t.get("status", "")).lower() == "cancelled")
        total = len(targets)

        # Частичный итог возникает, когда часть целей успешна, а часть со сбоем/отменена,
        # либо статус запуска явно partial
        is_partial = (
            run_status == "partial"
            or (succeeded_count > 0 and (failed_count > 0 or cancelled_count > 0))
        )

        self._partial_summary_frame.pack(fill=tk.X, pady=(0, 10))

        if is_partial:
            msg = (
                f"⚠ ЧАСТИЧНЫЙ ИТОГ ЗАПУСКА: успешно {succeeded_count}, "
                f"сбоев {failed_count}, отменено {cancelled_count} из {total} целей.\n"
                f"Для телефонов со сбоем доступно действие «Повторить только для этого телефона»."
            )
            self._lbl_partial_summary.configure(
                text=msg,
                style="Warning.TLabel",
            )
            self._lbl_run_status.configure(
                text=f"Завершено: частичный итог ({succeeded_count}/{total} успешно)",
                style="Warning.TLabel",
            )
        elif succeeded_count == total and total > 0:
            msg = f"✓ Все проверки успешно завершены ({succeeded_count} из {total} устройств готовы)."
            self._lbl_partial_summary.configure(
                text=msg,
                style="Success.TLabel",
            )
            self._lbl_run_status.configure(
                text="✓ Все цели успешно проверены",
                style="Success.TLabel",
            )
        elif failed_count == total and total > 0:
            msg = (
                f"✕ Все проверки завершились сбоем ({failed_count} из {total} устройств).\n"
                f"Откройте причины сбоя ниже."
            )
            self._lbl_partial_summary.configure(
                text=msg,
                style="Danger.TLabel",
            )
            self._lbl_run_status.configure(
                text="✕ Сбой проверки на всех целях",
                style="Danger.TLabel",
            )
        elif cancelled_count == total and total > 0:
            msg = f"⏹ Проверка отменена оператором для всех {total} целей."
            self._lbl_partial_summary.configure(
                text=msg,
                style="Status.TLabel",
            )
            self._lbl_run_status.configure(
                text="⏹ Проверка отменена",
                style="Status.TLabel",
            )
        else:
            msg = f"Итог проверки: успешно {succeeded_count}, сбоев {failed_count}, отменено {cancelled_count}."
            self._lbl_partial_summary.configure(
                text=msg,
                style="Status.TLabel",
            )

    def _render_target_row(self, target: dict[str, Any], is_run_active: bool) -> None:
        """Отрисовывает плашку отдельного устройства с результатами и кнопкой повтора."""
        device_id = str(target.get("device_id", ""))
        status = str(target.get("status", "queued")).lower()
        result = target.get("result") or {}

        # Ищем исходные метаданные устройства
        target_info = self._targets_by_id.get(device_id)
        display_name = target_info.name if target_info and target_info.name else device_id
        model_name = target_info.model if target_info and target_info.model else ""

        row_frame = ttk.Frame(self._targets_report_container, padding="8 6 8 6")
        row_frame.pack(fill=tk.X, pady=3)

        # Верхняя линия строки: имя устройства, модель, бейдж статуса
        top_line = ttk.Frame(row_frame)
        top_line.pack(fill=tk.X)

        title_text = f"{display_name}"
        if model_name:
            title_text += f" ({model_name})"
        lbl_dev = ttk.Label(top_line, text=title_text, font=theme.BOLD_FONT, style="Header.TLabel")
        lbl_dev.pack(side=tk.LEFT)

        status_style, status_text = self._format_status_badge(status)
        lbl_status = ttk.Label(top_line, text=status_text, style=status_style, font=theme.SMALL_FONT)
        lbl_status.pack(side=tk.RIGHT)

        # Детали шагов и ошибок
        details_frame = ttk.Frame(row_frame, padding="4 2 4 2")
        details_frame.pack(fill=tk.X, pady=(2, 0))

        if progress := target.get("progress"):
            step_id = progress["id"]
            title = STEP_LABELS.get(step_id, step_id)
            state = _STEP_PROGRESS.get(progress["status"], progress["status"])
            ttk.Label(details_frame, text=f"{title} · {state}", style="Status.TLabel").pack(anchor=tk.W)

        last_ok_step = result.get("last_ok_step")
        step_code = result.get("code")
        failed_step = result.get("step")
        safe_retry = result.get("safe_retry") is True

        if self._current_run and self._current_run.get("scenario") == PHONE_DIAGNOSTICS:
            labels = {
                "succeeded": ("Готово", "Status.TLabel"),
                "failed": ("Сбой", "Danger.TLabel"),
                "skipped": ("Не проверено", "Warning.TLabel"),
            }
            for step in result.get("steps", []):
                name = STEP_LABELS.get(step.get("id"), step.get("id"))
                state, style = labels.get(step.get("status"), ("Нет результата", "Status.TLabel"))
                details = step.get("summary")
                text = f"{name} · {state}"
                if details:
                    text += f" · {details}"
                elif step.get("code"):
                    text += f" · {ERROR_DESCRIPTIONS.get(step['code'], step['code'])}"
                ttk.Label(details_frame, text=text, style=style, wraplength=700, justify=tk.LEFT).pack(anchor=tk.W)
            ttk.Label(details_frame, text="Камера, микрофон, динамики и сенсор проверяются вручную.",
                      style="Status.TLabel", wraplength=700).pack(anchor=tk.W, pady=(4, 0))
        else:
            # Последний успешный шаг
            if last_ok_step:
                step_name = STEP_LABELS.get(str(last_ok_step), str(last_ok_step))
                last_ok_text = f"Последний успешный шаг: {step_name}"
            else:
                last_ok_text = "Последний успешный шаг: —"

            lbl_last_ok = ttk.Label(
                details_frame,
                text=last_ok_text,
                style="Status.TLabel",
                font=theme.SMALL_FONT,
            )
            lbl_last_ok.pack(anchor=tk.W)

            version = next(
                (step.get("version") for step in result.get("steps", []) if step.get("id") == "android_version"),
                None,
            )
            battery = result.get("battery")
            readings = []
            if version:
                readings.append(f"Android {version}")
            if battery is not None:
                readings.append(f"Заряд {battery}%")
            frame = next(
                (step for step in result.get("steps", []) if step.get("id") == "frame" and step.get("status") == "succeeded"),
                None,
            )
            if frame and "width" in frame and "height" in frame:
                readings.append(f"Кадр {frame['width']}×{frame['height']}")
            if readings:
                ttk.Label(details_frame, text=" · ".join(readings), style="Status.TLabel").pack(anchor=tk.W)

        # Причина сбоя
        if status == "failed":
            desc = ERROR_DESCRIPTIONS.get(str(step_code), "Неизвестная ошибка")
            step_name = STEP_LABELS.get(str(failed_step), str(failed_step or "неизвестно"))
            fail_text = f"Причина сбоя: шаг «{step_name}» [{step_code or 'ERR'}] — {desc}"
            lbl_fail = ttk.Label(
                details_frame,
                text=fail_text,
                style="Danger.TLabel",
                font=theme.SMALL_FONT,
            )
            lbl_fail.pack(anchor=tk.W, pady=(2, 0))

        # Действие: Повторить только для этого телефона (если safe_retry разрешён)
        action_line = ttk.Frame(row_frame)
        action_line.pack(fill=tk.X, pady=(4, 0))

        if safe_retry and (status in ("failed", "cancelled")):
            btn_retry = ttk.Button(
                action_line,
                text=f"Повторить только для {display_name}",
                style="Compact.TButton",
                command=lambda d=device_id: self.retry_target(d),
            )
            btn_retry.pack(side=tk.RIGHT)
            self._retry_buttons[device_id] = btn_retry
            # Во время активного запуска повтор временно блокируется
            if is_run_active:
                btn_retry.configure(state="disabled")
            else:
                btn_retry.configure(state="normal")

    @staticmethod
    def _format_status_badge(status: str) -> tuple[str, str]:
        """Возвращает стиль ttk и текст для бейджа статуса."""
        s = status.lower()
        if s == "succeeded":
            return "Success.TLabel", "✓ Успешно"
        if s == "failed":
            return "Danger.TLabel", "✕ Сбой"
        if s == "cancelled":
            return "Warning.TLabel", "⏹ Отменено"
        if s == "running":
            return "Header.TLabel", "● Выполняется…"
        if s == "queued":
            return "Status.TLabel", "◷ В очереди"
        return "Status.TLabel", status

    @staticmethod
    def _plural_devices(n: int) -> str:
        """Склонение слова 'устройство'."""
        if 11 <= n % 100 <= 19:
            return "устройств"
        rem = n % 10
        if rem == 1:
            return "устройстве"
        if rem in (2, 3, 4):
            return "устройствах"
        return "устройствах"

    # -------------------------------------------------------------------------
    # Публичный контракт
    # -------------------------------------------------------------------------

    def set_targets(
        self,
        rows: Sequence[Any],
        excluded: Sequence[Mapping[str, Any] | Any] | None = None,
        *,
        warning: str | None = None,
    ) -> None:
        """Принимает выбранные в «Парке» телефоны и обновляет карточку проверки.

        Перед подтверждением сохраняет и отображает список исключённых целей с причинами.
        Сбрасывает подтверждение области, требуя явного подтверждения для
        каждого нового набора целей.
        """
        targets: list[TargetRow] = []
        for raw in rows:
            try:
                targets.append(TargetRow.from_raw(raw))
            except Exception:
                continue

        self._targets = targets
        self._targets_by_id = {t.device_id: t for t in targets}

        norm_excluded: list[dict[str, Any]] = []
        if excluded:
            for ex in excluded:
                if isinstance(ex, dict):
                    norm_excluded.append({
                        "device_id": str(ex.get("device_id", "")),
                        "name": str(ex.get("name") or ex.get("device_id", "")),
                        "reason": str(ex.get("reason", "Исключено")),
                    })
                elif hasattr(ex, "device_id"):
                    norm_excluded.append({
                        "device_id": str(getattr(ex, "device_id")),
                        "name": str(getattr(ex, "name", None) or getattr(ex, "device_id")),
                        "reason": str(getattr(ex, "reason", "Исключено")),
                    })
        self._excluded_targets = norm_excluded

        # Безопасность: сбрасываем подтверждение при смене набора целей
        self._scope_confirmed_var.set(False)
        self._lbl_confirm_warning.configure(text=warning or "")

        self._update_readiness_card()

    def handle_target_lost_readiness(self, device_id: str, reason: str = "USB отключён") -> bool:
        """Исключает цель из списка готовых, если она потеряла готовность до старта.

        Объясняет изменение оператору, переносит устройство в исключённые
        и требует подтвердить новый состав области запуска заново.
        Возврат провода не должен молча возвращать телефон в просмотренный список.
        """
        target = next((t for t in self._targets if t.device_id == device_id), None)
        if target is None:
            return False

        if self._is_active_run():
            return False

        self._targets = [t for t in self._targets if t.device_id != device_id]
        self._targets_by_id.pop(device_id, None)

        name = target.name or target.device_id
        self._excluded_targets.append({
            "device_id": device_id,
            "name": name,
            "reason": f"Потеряна готовность ({reason})",
        })

        # Требуем подтвердить новый состав заново
        self._scope_confirmed_var.set(False)
        warning_msg = f"Устройство {name} потеряло готовность ({reason}) и исключено. Подтвердите новый состав заново."
        self._lbl_confirm_warning.configure(text=warning_msg)

        self._update_readiness_card()
        return True

    def get_excluded_targets(self) -> list[dict[str, Any]]:
        """Возвращает список исключённых целей с причинами."""
        return [dict(ex) for ex in self._excluded_targets]

    def set_launch_pending(self, pending: bool) -> None:
        self._launch_pending = pending
        self._update_start_button_state()

    def set_run(self, snapshot: Mapping[str, Any] | None) -> None:
        """Принимает снимок выполнения, совместимый с desktop/run_store.py."""
        if snapshot is None:
            self._current_run = None
        else:
            self._current_run = dict(snapshot)

        self._update_run_card()

    def get_battery_threshold(self) -> int:
        """Возвращает текущий установленный порог заряда батареи (0–100)."""
        val = self._battery_threshold_var.get()
        return max(0, min(100, val))

    def set_battery_threshold(self, value: int) -> None:
        """Устанавливает порог заряда батареи с валидацией 0–100."""
        if not isinstance(value, int) or isinstance(value, bool):
            raise ValueError(f"Порог батареи должен быть целым числом, получено {value!r}")
        if not (0 <= value <= 100):
            raise ValueError(f"Порог батареи должен быть в диапазоне 0..100, получено {value}")
        self._battery_threshold_var.set(value)
        self._lbl_battery_val.configure(text=f"{value}%")

    def is_scope_confirmed(self) -> bool:
        """Проверяет, подтвердил ли оператор область запуска."""
        return bool(self._scope_confirmed_var.get())

    def confirm_scope(self, confirmed: bool = True, *, warning: str | None = None) -> None:
        """Подтверждает область запуска и обновляет её привязку."""
        if confirmed and self.on_confirm_scope is not None:
            warning = self.on_confirm_scope([target.device_id for target in self._targets])
        self._scope_confirmed_var.set(bool(confirmed) and warning is None)
        self._lbl_confirm_warning.configure(text=warning or "")
        self._update_start_button_state()

    def start_run(self) -> bool:
        """Инициирует запуск проверки с валидацией целей и подтверждения области.

        Возвращает:
            True, если запуск инициирован и коллбэк вызван;
            False, если запуск отклонен (нет целей, нет подтверждения или сценарий уже идет).
        """
        if self._launch_pending or self._is_active_run():
            return False

        if not self._targets:
            self._lbl_confirm_warning.configure(
                text="Ошибка: нет выбранных телефонов для запуска."
            )
            return False

        if not self.is_scope_confirmed():
            self._lbl_confirm_warning.configure(
                text="⚠ Требуется подтверждение области перед запуском!"
            )
            return False

        self._lbl_confirm_warning.configure(text="")

        target_ids = [t.device_id for t in self._targets]
        if self._is_phone_diagnostics():
            self.on_start_phone_diagnostics(target_ids)
        elif self._is_usb_diagnostics():
            self.on_start_diagnostics(target_ids, self._check_frame_var.get())
        elif (custom := self._custom_scenario()) is not None:
            try:
                supplied = {
                    name: type(custom.parameters[name].default)(variable.get())
                    for name, variable in self._custom_params.items()
                }
                params = custom.normalize(supplied)
            except ValueError:
                self._lbl_confirm_warning.configure(text="Проверьте параметры сценария.")
                return False
            self.on_start_scenario(target_ids, scenario=custom.id, **params)
        elif self.on_start:
            self.on_start(target_ids, self.get_battery_threshold())

        return True

    def cancel_run(self) -> None:
        """Инициирует отмену активного выполнения."""
        if self.on_cancel and self._is_active_run():
            self.on_cancel()

    def retry_target(self, device_id: str) -> None:
        """Инициирует адресный повтор сценария для конкретного устройства."""
        if self.on_retry and self._current_run and not self._is_active_run():
            for target in self._current_run.get("targets", []):
                if target.get("device_id") == device_id and target.get("status") in {"failed", "cancelled"}:
                    if (target.get("result") or {}).get("safe_retry") is True:
                        self.on_retry(device_id)
                    return

    def is_partial_summary_visible(self) -> bool:
        """Возвращает True, если блок частичного итога отображается."""
        return self._partial_summary_frame.winfo_manager() == "pack"

    def get_partial_summary_text(self) -> str:
        """Возвращает текст текущего сообщения частичного итога."""
        return self._lbl_partial_summary.cget("text")

    def get_targets(self) -> list[dict[str, Any]]:
        """Возвращает список текущих целей в виде словарей."""
        return [
            {
                "device_id": t.device_id,
                "name": t.name,
                "model": t.model,
                "battery": t.battery,
                "status": t.status,
            }
            for t in self._targets
        ]


# -----------------------------------------------------------------------------
# Демонстрационный стенд с вымышленными данными
# -----------------------------------------------------------------------------

def _run_demo() -> None:
    """Запускает демонстрационный стенд с вымышленными данными и симулятором."""
    root = tk.Tk()
    root.title("DroidHub Desktop · Скрипты (Демо)")
    root.geometry("880x740")
    theme.install(root)

    demo_targets = [
        {"device_id": "dev_01", "name": "A-01", "model": "Realme C30s", "battery": 86, "status": "Готов · USB"},
        {"device_id": "dev_02", "name": "A-02", "model": "Redmi Note 11", "battery": 63, "status": "Готов · USB"},
        {"device_id": "dev_03", "name": "A-03", "model": "Galaxy A12", "battery": 14, "status": "Готов · USB"},
    ]

    current_sim_step = 0
    sim_timer_id: str | None = None

    def on_demo_start(target_ids: list[str], min_battery: int) -> None:
        nonlocal current_sim_step, sim_timer_id
        current_sim_step = 0

        # Начальный снимок: все цели в очереди
        snapshot = {
            "run_id": "demo_run_101",
            "scenario": "readiness",
            "status": "running",
            "params": {"min_battery": min_battery},
            "targets": [
                {"device_id": tid, "status": "queued", "result": None}
                for tid in target_ids
            ],
        }
        view.set_run(snapshot)

        def step_sim() -> None:
            nonlocal current_sim_step, sim_timer_id
            current_sim_step += 1

            if current_sim_step == 1:
                # Шаг 1: перевод в running
                snap = {
                    "run_id": "demo_run_101",
                    "scenario": "readiness",
                    "status": "running",
                    "params": {"min_battery": min_battery},
                    "targets": [
                        {"device_id": "dev_01", "status": "running", "result": {"last_ok_step": "transport"}},
                        {"device_id": "dev_02", "status": "running", "result": {"last_ok_step": "transport"}},
                        {"device_id": "dev_03", "status": "running", "result": {"last_ok_step": "transport"}},
                    ],
                }
                view.set_run(snap)
                sim_timer_id = root.after(700, step_sim)

            elif current_sim_step == 2:
                # Шаг 2: первые два успешно, третий завершается с ошибкой BATTERY_LOW
                snap = {
                    "run_id": "demo_run_101",
                    "scenario": "readiness",
                    "status": "partial",  # Все цели завершены, результат частичный!
                    "params": {"min_battery": min_battery},
                    "targets": [
                        {
                            "device_id": "dev_01",
                            "status": "succeeded",
                            "result": {
                                "device_id": "dev_01",
                                "status": "succeeded",
                                "step": "check_threshold",
                                "last_ok_step": "check_threshold",
                                "code": None,
                                "safe_retry": True,
                            },
                        },
                        {
                            "device_id": "dev_02",
                            "status": "succeeded",
                            "result": {
                                "device_id": "dev_02",
                                "status": "succeeded",
                                "step": "check_threshold",
                                "last_ok_step": "check_threshold",
                                "code": None,
                                "safe_retry": True,
                            },
                        },
                        {
                            "device_id": "dev_03",
                            "status": "failed",
                            "result": {
                                "device_id": "dev_03",
                                "status": "failed",
                                "step": "check_threshold",
                                "last_ok_step": "battery",
                                "code": "BATTERY_LOW",
                                "safe_retry": True,
                            },
                        },
                    ],
                }
                view.set_run(snap)

        sim_timer_id = root.after(500, step_sim)

    def on_demo_cancel() -> None:
        nonlocal sim_timer_id
        if sim_timer_id:
            root.after_cancel(sim_timer_id)
            sim_timer_id = None
        cancelled_snap = {
            "run_id": "demo_run_101",
            "scenario": "readiness",
            "status": "cancelled",
            "targets": [
                {
                    "device_id": "dev_01",
                    "status": "cancelled",
                    "result": {"step": "transport", "last_ok_step": None, "safe_retry": True},
                },
                {
                    "device_id": "dev_02",
                    "status": "cancelled",
                    "result": {"step": "transport", "last_ok_step": None, "safe_retry": True},
                },
                {
                    "device_id": "dev_03",
                    "status": "cancelled",
                    "result": {"step": "transport", "last_ok_step": None, "safe_retry": True},
                },
            ],
        }
        view.set_run(cancelled_snap)

    def on_demo_retry(device_id: str) -> None:
        # Имитируем повторную успешную проверку только для выбранного телефона
        retry_snap = {
            "run_id": "demo_run_102",
            "scenario": "readiness",
            "status": "succeeded",
            "targets": [
                {
                    "device_id": device_id,
                    "status": "succeeded",
                    "result": {
                        "device_id": device_id,
                        "status": "succeeded",
                        "step": "check_threshold",
                        "last_ok_step": "check_threshold",
                        "safe_retry": True,
                    },
                }
            ],
        }
        view.set_run(retry_snap)

    view = ScriptsView(
        root,
        on_start=on_demo_start,
        on_cancel=on_demo_cancel,
        on_retry=on_demo_retry,
    )
    view.pack(fill=tk.BOTH, expand=True)
    view.set_targets(demo_targets)

    root.mainloop()


if __name__ == "__main__":
    _run_demo()
