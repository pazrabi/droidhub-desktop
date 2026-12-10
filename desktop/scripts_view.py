"""Компонент «Скрипты» (ScriptsView) для запуска сценариев и разбора отчётов.

Реализован на базе Tkinter/ttk в теме DroidHub в соответствии со стратегией
docs/desktop-strategy.md. Включает карточку «Проверка готовности», выбор
порога заряда 0–100, обязательное подтверждение области перед запуском,
отображение хода выполнения, последнего успешного шага, причины сбоя,
адресного повтора при safe_retry и вывод частичного итога строго после
завершения всех целей.
"""

from __future__ import annotations

import tkinter as tk
from dataclasses import dataclass
from tkinter import ttk
from typing import Any, Callable, Mapping, Sequence

from desktop import scrolling, theme
from desktop.edit_shortcuts import bind_edit_shortcuts
from desktop.readiness_scenario import FULL_DIAGNOSTICS, READINESS
from desktop.scenario_registry import SCENARIOS, Scenario
from desktop.script_run_report import TERMINAL_TARGET_STATUSES, ScriptRunReport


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
        on_start_scenario: Callable[..., None] | None = None,
        on_choose_targets: Callable[[], None] | None = None,
        on_confirm_scope: Callable[[list[str]], str | None] | None = None,
        on_cancel: Callable[[], None] | None = None,
        on_retry: Callable[[str], None] | None = None,
        on_new_run: Callable[[], None] | None = None,
        get_saved_account: Callable[[tk.Misc], str | None] | None = None,
        on_resume_checkpoint: Callable[[str], None] | None = None,
        on_reconcile_input: Callable[[str], None] | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(parent, **kwargs)
        self.on_start = on_start
        self.on_start_scenario = on_start_scenario
        self._custom_params: dict[str, tk.Variable] = {}
        self._custom_controls: list[ttk.Widget] = []
        self.on_choose_targets = on_choose_targets
        self.on_confirm_scope = on_confirm_scope
        self.on_cancel = on_cancel
        self.on_retry = on_retry
        self._get_saved_account = get_saved_account
        self._on_resume_checkpoint = on_resume_checkpoint
        self._on_reconcile_input = on_reconcile_input

        # Внутреннее состояние
        self._targets: list[TargetRow] = []
        self._targets_by_id: dict[str, TargetRow] = {}
        self._excluded_targets: list[dict[str, Any]] = []
        self._current_run: dict[str, Any] | None = None
        self._launch_pending = False

        # Переменные формы
        self._battery_threshold_var = tk.IntVar(master=self, value=20)
        self._scenario = FULL_DIAGNOSTICS if on_start_scenario is not None else READINESS
        self._scope_confirmed_var = tk.BooleanVar(master=self, value=False)

        self._create_widgets(on_new_run=on_new_run)
        self._update_scenario_options()
        self._update_readiness_card()
        self._update_run_card()

    # -------------------------------------------------------------------------
    # Построение интерфейса
    # -------------------------------------------------------------------------

    def _create_widgets(self, *, on_new_run: Callable[[], None] | None) -> None:
        # Корневой контейнер с overlay-прокруткой
        self._canvas = tk.Canvas(self, background=theme.BACKGROUND, highlightthickness=0)
        self._scrollbar = scrolling.attach_scrollbar(self._canvas)
        scrolling.enable_canvas_scroll(self._canvas)
        self._content = ttk.Frame(self._canvas)

        self._content.bind(
            "<Configure>",
            lambda _e: self._sync_scrollregion(),
        )
        self._window_id = self._canvas.create_window((0, 0), window=self._content, anchor=tk.NW)
        self._canvas.bind(
            "<Configure>",
            self._on_canvas_configure,
        )

        self._canvas.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)

        # 1. Карточка «Запуск сценария» (показывается, когда отчёт не открыт)
        self._build_readiness_card()

        # 2. Отдельный экран «Отчёт запуска» (показывается вместо формы, когда открыт отчёт/запуск)
        self._run_report = ScriptRunReport(
            self._content,
            on_retry=self.retry_target,
            on_new_run=on_new_run,
            on_resume_checkpoint=self._on_resume_checkpoint,
            on_reconcile_input=self._on_reconcile_input,
        )

    def _on_canvas_configure(self, event: tk.Event) -> None:
        self._canvas.itemconfig(self._window_id, width=event.width)
        self._sync_scrollregion()

    def _sync_scrollregion(self) -> None:
        try:
            if not self._canvas.winfo_exists():
                return
            bbox = self._canvas.bbox("all")
            if bbox is not None:
                self._canvas.configure(scrollregion=bbox)
        except tk.TclError:
            pass

    def _build_readiness_card(self) -> None:
        """Создает первую карточку: Запуск сценария / Проверка готовности."""
        self._card_readiness = ttk.Frame(
            self._content,
            style="Panel.TFrame",
            padding=(16, 14),
        )
        self._card_readiness.pack(fill=tk.X, padx=16, pady=(12, 6))

        # Верхняя информационная полоса
        header_bar = ttk.Frame(self._card_readiness, style="Surface.TFrame")
        header_bar.pack(fill=tk.X, pady=(0, 10))

        self._lbl_scenario_description = ttk.Label(
            header_bar,
            text="Сценарий проверки связи, версии ОС и заряда",
            style="Title.Surface.TLabel",
            wraplength=520,
            justify=tk.LEFT,
        )
        self._lbl_scenario_description.pack(side=tk.LEFT, fill=tk.X, expand=True)
        self._card_readiness.bind(
            "<Configure>",
            lambda e: self._lbl_scenario_description.configure(wraplength=max(260, e.width - 48)),
            add="+",
        )

        # Область точного списка выбранных устройств
        targets_header = ttk.Frame(self._card_readiness, style="Surface.TFrame")
        targets_header.pack(fill=tk.X, pady=(0, 6))
        ttk.Label(
            targets_header,
            text="Выбранные телефоны",
            style="Status.Surface.TLabel",
        ).pack(side=tk.LEFT)
        if self.on_choose_targets:
            ttk.Button(
                targets_header, text="Выбрать телефоны…",
                style="Surface.TButton", command=self.on_choose_targets,
            ).pack(side=tk.RIGHT)

        # Таблица выбранных телефонов
        self._targets_table_frame = ttk.Frame(self._card_readiness, style="Surface.TFrame")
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
        self._targets_tree.pack(side=tk.LEFT, fill=tk.X, expand=True)
        scrolling.attach_scrollbar(self._targets_tree)

        self._lbl_empty_targets = ttk.Label(
            self._card_readiness,
            text="В «Парке» не выбрано ни одного телефона. Выберите устройства для запуска.",
            style="Warning.Surface.TLabel",
        )

        # Сводка и список исключённых устройств
        self._lbl_targets_summary = ttk.Label(
            self._card_readiness,
            text="",
            style="Status.Surface.TLabel",
        )

        self._excluded_frame = ttk.Frame(
            self._card_readiness,
            style="Surface.TFrame",
            padding=(0, 4, 0, 6),
        )
        ttk.Label(
            self._excluded_frame,
            text="Исключённые устройства (не войдут в запуск)",
            style="Status.Surface.TLabel",
        ).pack(anchor=tk.W, pady=(0, 4))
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
        self._excluded_tree.pack(side=tk.LEFT, fill=tk.X, expand=True)
        scrolling.attach_scrollbar(self._excluded_tree)

        # Панель настройки параметров
        param_box = ttk.Frame(self._card_readiness, style="Surface.TFrame", padding=(0, 6, 0, 8))
        param_box.pack(fill=tk.X, pady=(4, 8))
        self._custom_options = ttk.Frame(param_box, style="Surface.TFrame")
        self._battery_options = ttk.Frame(param_box, style="Surface.TFrame")
        self._battery_options.pack(fill=tk.X)
        lbl_threshold = ttk.Label(
            self._battery_options,
            text="Порог заряда (0–100%):",
            style="Header.Surface.TLabel",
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
            style="Header.Surface.TLabel",
            width=5,
            anchor=tk.W,
        )
        self._lbl_battery_val.pack(side=tk.LEFT)

        # Панель подтверждения области и запуска (2 чистые строки: действия + предупреждение ниже)
        confirm_box = ttk.Frame(self._card_readiness, style="Surface.TFrame", padding=(0, 10, 0, 0))
        confirm_box.pack(fill=tk.X, pady=(6, 0))

        confirm_row = ttk.Frame(confirm_box, style="Surface.TFrame")
        confirm_row.pack(fill=tk.X)

        self._chk_confirm = ttk.Checkbutton(
            confirm_row,
            text="Подтверждаю область запуска (0 устройств)",
            variable=self._scope_confirmed_var,
            command=self._on_confirm_toggled,
            style="Surface.TCheckbutton",
        )
        self._chk_confirm.pack(side=tk.LEFT, padx=(0, 14))

        self._btn_start = ttk.Button(
            confirm_row,
            text="Запустить проверку",
            style="Surface.Primary.TButton",
            command=self.start_run,
        )
        self._btn_start.pack(side=tk.RIGHT, padx=(8, 0))

        self._btn_cancel = ttk.Button(
            confirm_row,
            text="Отмена",
            style="Surface.Danger.TButton",
            command=self.cancel_run,
            state="disabled",
        )
        self._btn_cancel.pack(side=tk.RIGHT)

        self._lbl_confirm_warning = ttk.Label(
            confirm_box,
            text="",
            style="Warning.Surface.TLabel",
            wraplength=680,
            justify=tk.LEFT,
        )
        self._lbl_confirm_warning.pack(anchor=tk.W, fill=tk.X, pady=(6, 0))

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
        if self._scenario != scenario:
            self._scenario = scenario
            self._update_scenario_options()
            self._invalidate_confirmation()

    def _invalidate_confirmation(self) -> None:
        self.confirm_scope(False)

    def _custom_scenario(self) -> Scenario | None:
        return SCENARIOS[self._scenario] if self.on_start_scenario is not None else None

    def _build_custom_options(self, scenario: Scenario) -> None:
        self._custom_options.columnconfigure(1, weight=1)
        row_idx = 0
        for name, parameter in scenario.parameters.items():
            label = parameter.label or name
            if isinstance(parameter.default, bool):
                variable = tk.BooleanVar(master=self._custom_options, value=parameter.default)
                control = ttk.Checkbutton(
                    self._custom_options, text=label, variable=variable, style="Surface.TCheckbutton",
                )
                control.grid(row=row_idx, column=0, columnspan=2, sticky=tk.W, pady=4)
            else:
                ttk.Label(
                    self._custom_options, text=label, style="Status.Surface.TLabel", width=24, anchor=tk.W,
                ).grid(row=row_idx, column=0, sticky=tk.W, padx=(0, 12), pady=5)
                field_holder = ttk.Frame(self._custom_options, style="Surface.TFrame")
                field_holder.grid(row=row_idx, column=1, sticky=tk.W, pady=5)
                if parameter.choices is not None:
                    variable = tk.StringVar(master=field_holder, value=str(parameter.default))
                    control = ttk.Combobox(
                        field_holder,
                        textvariable=variable,
                        values=parameter.choices,
                        state="readonly",
                        style="Surface.TCombobox",
                        width=24,
                    )
                elif (
                    isinstance(parameter.default, int)
                    and parameter.minimum is not None
                    and parameter.maximum is not None
                ):
                    variable = tk.StringVar(master=field_holder, value=str(parameter.default))
                    control = ttk.Spinbox(
                        field_holder,
                        from_=parameter.minimum,
                        to=parameter.maximum,
                        textvariable=variable,
                        width=10,
                    )
                    bind_edit_shortcuts(control)
                else:
                    variable = tk.StringVar(master=field_holder, value=str(parameter.default))
                    control = ttk.Entry(field_holder, textvariable=variable, style="Surface.TEntry", width=28)
                    bind_edit_shortcuts(control)
                control.pack(side=tk.LEFT)
            variable.trace_add("write", lambda *_: self._invalidate_confirmation())
            self._custom_params[name] = variable
            self._custom_controls.append(control)
            if name == "account_entry_id" and self._get_saved_account is not None:
                picker = ttk.Button(
                    field_holder, text="Из Хранилища…", style="Surface.TButton",
                    command=lambda entry=control, field=variable: self._use_saved_account(entry, field),
                )
                picker.pack(side=tk.LEFT, padx=(8, 0))
                self._custom_controls.append(picker)
            row_idx += 1
        self._custom_options.pack(fill=tk.X, pady=(4, 4))

    def _use_saved_account(self, entry: ttk.Widget, field: tk.Variable) -> None:
        if self._get_saved_account is not None:
            selected = self._get_saved_account(entry)
            if selected is not None and entry.winfo_exists():
                field.set(selected)

    def _update_scenario_options(self) -> None:
        self._custom_options.pack_forget()
        self._custom_params.clear()
        self._custom_controls.clear()
        for child in self._custom_options.winfo_children():
            child.destroy()
        if (custom := self._custom_scenario()) is not None:
            self._battery_options.pack_forget()
            self._build_custom_options(custom)
            description = custom.catalog_description or custom.title
        else:
            self._battery_options.pack(fill=tk.X)
            description = "Сценарий проверки связи, версии ОС и заряда"
        self._lbl_scenario_description.configure(text=description)

    def _update_start_button_state(self) -> None:
        """Активирует или блокирует кнопку запуска в зависимости от подтверждения."""
        is_running = self._launch_pending or self._is_active_run()
        has_targets = len(self._targets) > 0
        confirmed = self._scope_confirmed_var.get()
        for control in self._custom_controls:
            if is_running:
                control.configure(state="disabled")
            elif isinstance(control, ttk.Combobox):
                control.configure(state="readonly")
            else:
                control.configure(state="normal")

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
                str(t.get("status", "")).lower() in TERMINAL_TARGET_STATUSES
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
        can_cancel = self._run_report.render(self._current_run, self._targets_by_id)
        self._btn_cancel.configure(state="normal" if can_cancel else "disabled")
        # Разделяем форму запуска и экран отчёта: когда открыт отчёт или идёт запуск,
        # показываем чистый экран отчёта целиком вместо склейки двух экранов.
        if self._current_run is not None:
            if self._card_readiness.winfo_manager():
                self._card_readiness.pack_forget()
            if not self._run_report.winfo_manager():
                self._run_report.pack(fill=tk.BOTH, expand=True, padx=16, pady=(12, 16))
                self._canvas.yview_moveto(0.0)
        else:
            if self._run_report.winfo_manager():
                self._run_report.pack_forget()
            if not self._card_readiness.winfo_manager():
                self._card_readiness.pack(fill=tk.X, padx=16, pady=(12, 16))
                self._canvas.yview_moveto(0.0)
        self._update_start_button_state()
        self.after_idle(self._sync_scrollregion)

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
        if (custom := self._custom_scenario()) is not None:
            try:
                supplied = {
                    name: type(custom.parameters[name].default)(variable.get())
                    for name, variable in self._custom_params.items()
                }
                params = custom.normalize(supplied)
            except (ValueError, tk.TclError):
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
        return self._run_report.is_partial_summary_visible()

    def get_partial_summary_text(self) -> str:
        """Возвращает текст текущего сообщения частичного итога."""
        return self._run_report.get_partial_summary_text()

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
