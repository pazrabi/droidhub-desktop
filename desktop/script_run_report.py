"""Отчёт запуска сценария и результаты по телефонам."""

from __future__ import annotations

import tkinter as tk
from tkinter import ttk
from typing import TYPE_CHECKING, Any, Callable, Mapping

from desktop import scrolling, theme
from desktop.package_check import APP_NOT_INSTALLED, STEP_INSTALLED_APP
from desktop.readiness_scenario import FULL_DIAGNOSTICS, PHONE_DIAGNOSTICS
from desktop.scenario_registry import SCENARIOS

if TYPE_CHECKING:
    from desktop.scripts_view import TargetRow


SCENARIO_LABELS = {scenario.id: scenario.title for scenario in SCENARIOS.values()}

_STEP_PROGRESS = {"succeeded": "готово", "failed": "сбой", "skipped": "пропущено"}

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
    "network_preflight": "Проверка страны и IP",
    "hardware": "Возможности по данным Android",
    "account_lookup": "Подбор аккаунта",
    "plan_check": "Проверка плана отлеги",
    "env_check": "Проверка обстановки телефона",
    "env_setup": "Настройка гео и окружения",
    "app_launch": "Запуск приложения",
    "auth": "Авторизация",
    "warmup": "Прогрев аккаунта",
    "control": "Проверка управления",
    "settings_screen": "Состояние экрана",
    "settings_intent": "Запись намерения",
    "settings_open": "Управление через USB · окно настроек Android",
    "settings_reconciled": "Сверка окна настроек",
}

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
    "ACCOUNT_NOT_ASSIGNED": "Запись аккаунта недоступна в Хранилище",
    "USB_INPUT_BUSY": "Телефон уже управляется другим действием",
    "INPUT_NOT_SENT": "Команда не отправлена",
    "INPUT_OUTCOME_UNKNOWN": "Исход USB-команды неизвестен. Сверьте экран телефона и запустите «Диагностику телефона» с проверкой управления (или input-reconcile).",
    "SCREEN_ASLEEP": "Разблокируйте телефон и оставьте экран включённым",
    "SETTINGS_VISIBLE": "Окно настроек Android видно",
    "SINGLE_MODE_MULTIPLE_TARGETS": "Одиночный режим недопустим для нескольких устройств",
    "AUTH_FAILED": "Не удалось ввести учетные данные аккаунта",
    "APP_NOT_FOUND": "Приложение для прогрева не найдено на устройстве",
    "POOL_FILE_NOT_FOUND": "Файл пула аккаунтов не найден",
    "POOL_EMPTY": "В пуле недостаточно свободных аккаунтов",
    "NETWORK_COUNTRY_MISMATCH": "Страна выходного IP не соответствует требованиям",
    "ENV_MISMATCH": "Часовой пояс или язык телефона не соответствует региону прогрева",
    "WARMUP_DAY_COOLDOWN": "Сессия прогрева за сегодня уже выполнена (соблюдается отлега по дням)",
    "WARMUP_REGION_LOCKED": "Регион прогрева не совпадает с ранее начатым планом аккаунта",
    "WARMUP_DEVICE_MISMATCH": "Аккаунт привязан к другому телефону в текущем плане отлеги",
    "AUTH_NOT_CONFIRMED": "Не удалось подтвердить вход в целевой Google-аккаунт на телефоне",
    "AUTH_2FA_REQUIRED": "Запрошен код 2FA (добавьте 32-символьный ключ в заметки Хранилища или подтвердите вручную)",
    "AUTH_CHALLENGE_REQUIRED": "Google запросил капчу или SMS-проверку — требуется ручное подтверждение",
    "WARMUP_PLAN_PAUSED": "План прогрева поставлен на паузу",
    "ACCOUNT_MISMATCH": "На телефоне или в браузере активен другой Google-аккаунт",
}

TERMINAL_TARGET_STATUSES = frozenset({"succeeded", "failed", "cancelled"})


class ScriptRunReport(ttk.Frame):
    """Ход выполнения и итог сценария по каждой цели."""

    def __init__(
        self,
        parent: tk.Misc,
        *,
        on_retry: Callable[[str], None],
        on_new_run: Callable[[], None] | None,
        on_resume_checkpoint: Callable[[str], None] | None = None,
        on_reconcile_input: Callable[[str], None] | None = None,
    ) -> None:
        super().__init__(parent, style="Panel.TFrame", padding=(16, 14))
        self.on_retry = on_retry
        self.on_resume_checkpoint = on_resume_checkpoint
        self.on_reconcile_input = on_reconcile_input
        self._retry_buttons: dict[str, ttk.Button] = {}
        self._last_snapshot: Mapping[str, Any] | None = None
        self._last_targets_by_id: Mapping[str, TargetRow] = {}

        top_bar = ttk.Frame(self, style="Surface.TFrame")
        top_bar.pack(fill=tk.X, pady=(0, 8))
        ttk.Label(top_bar, text="Отчёт запуска", style="Title.Surface.TLabel").pack(side=tk.LEFT)

        self._btn_new_run = (
            ttk.Button(top_bar, text="Новый запуск", style="Surface.Primary.TButton", command=on_new_run)
            if on_new_run is not None else None
        )
        self._btn_popout = ttk.Button(
            top_bar, text="В отдельном окне", style="Surface.TButton", command=self.open_detached_window,
        )

        # Верхняя статусная панель выполнения
        self._run_header_bar = ttk.Frame(self, style="Surface.TFrame")
        self._run_header_bar.pack(fill=tk.X, pady=(0, 10))

        self._lbl_run_status = ttk.Label(
            self._run_header_bar,
            text="Запуск не активен. Ожидание старта.",
            style="Status.Surface.TLabel",
        )
        self._lbl_run_status.pack(side=tk.LEFT)

        self._lbl_run_id = ttk.Label(
            self._run_header_bar,
            text="",
            font=theme.MONO_FONT,
            style="Status.Surface.TLabel",
        )
        self._lbl_run_id.pack(side=tk.RIGHT)

        self._lbl_run_exclusions = ttk.Label(
            self, style="Warning.Surface.TLabel", justify=tk.LEFT, wraplength=760,
        )

        # Рамка итога (выводится ТОЛЬКО после завершения всех целей)
        self._partial_summary_frame = ttk.Frame(
            self,
            style="Alert.Warning.TFrame",
            padding=(12, 9),
        )
        self._lbl_partial_summary = ttk.Label(
            self._partial_summary_frame,
            text="",
            font=theme.BOLD_FONT,
            foreground=theme.WARNING,
            background=theme.WARNING_BG,
            wraplength=760,
        )
        self._lbl_partial_summary.pack(fill=tk.X)

        # Контейнер для строк отчёта по устройствам
        self._targets_report_container = ttk.Frame(self, style="Surface.TFrame")
        self._targets_report_container.pack(fill=tk.BOTH, expand=True, pady=(4, 0))

    def open_detached_window(self) -> None:
        """Открывает текущий отчёт в отдельном прокручиваемом окне."""
        if not self._last_snapshot:
            return
        win = tk.Toplevel(self.winfo_toplevel())
        scenario_label = SCENARIO_LABELS.get(self._last_snapshot.get("scenario"), "Отчёт запуска")
        win.title(f"Отчёт — {scenario_label}")
        win.geometry("760x560")
        win.minsize(560, 400)
        win.configure(background=theme.BACKGROUND)
        win.bind("<Escape>", lambda _e: win.destroy())

        canvas = tk.Canvas(win, bg=theme.BACKGROUND, highlightthickness=0)
        scrolling.attach_scrollbar(canvas)
        scrolling.enable_canvas_scroll(canvas)
        body = ttk.Frame(canvas)
        win_id = canvas.create_window((0, 0), window=body, anchor=tk.NW)
        body.bind("<Configure>", lambda _e: canvas.configure(scrollregion=canvas.bbox("all")))
        canvas.bind("<Configure>", lambda e: canvas.itemconfig(win_id, width=e.width))
        canvas.pack(fill=tk.BOTH, expand=True)

        report = ScriptRunReport(
            body,
            on_retry=self.on_retry,
            on_new_run=None,
            on_resume_checkpoint=self.on_resume_checkpoint,
            on_reconcile_input=self.on_reconcile_input,
        )
        report._btn_popout.pack_forget()
        report.pack(fill=tk.BOTH, expand=True, padx=16, pady=16)
        report.render(self._last_snapshot, self._last_targets_by_id)
        report._btn_popout.pack_forget()

        footer = ttk.Frame(win, padding=(16, 8, 16, 12))
        footer.pack(fill=tk.X, side=tk.BOTTOM)
        ttk.Button(footer, text="Закрыть", style="Quiet.TButton", command=win.destroy).pack(side=tk.RIGHT)

    def render(
        self, snapshot: Mapping[str, Any] | None, targets_by_id: Mapping[str, TargetRow],
    ) -> bool:
        """Отрисовывает отчёт и возвращает доступность отмены."""
        self._last_snapshot = snapshot
        self._last_targets_by_id = dict(targets_by_id)
        # Очищаем динамические строки устройств
        for child in self._targets_report_container.winfo_children():
            child.destroy()
        self._retry_buttons.clear()

        if not snapshot:
            if self._btn_new_run is not None:
                self._btn_new_run.pack_forget()
            self._btn_popout.pack_forget()
            self._lbl_run_status.configure(
                text="Запуск не активен. Выберите цели и запустите проверку.",
                style="Status.Surface.TLabel",
            )
            self._lbl_run_id.configure(text="")
            self._lbl_run_exclusions.pack_forget()
            self._partial_summary_frame.pack_forget()
            return False

        run_status = str(snapshot.get("status", "queued")).lower()
        run_id = str(snapshot.get("run_id", ""))
        targets = snapshot.get("targets", [])

        plan = snapshot.get("execution_plan")
        if run_id:
            scenario_label = SCENARIO_LABELS.get(snapshot.get("scenario"), "")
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
                str(t.get("status", "")).lower() in TERMINAL_TARGET_STATUSES
                for t in targets
            )
        )
        is_active = (run_status in ("queued", "running")) and not all_terminal

        if self._btn_new_run is not None:
            self._btn_new_run.pack(side=tk.RIGHT, padx=(6, 0))
        self._btn_popout.pack(side=tk.RIGHT)

        if is_active:
            self._lbl_run_status.configure(
                text="В очереди на выполнение" if run_status == "queued" else "● Выполняется сценарий…",
                style="Header.Surface.TLabel",
            )

        # ЧАСТИЧНЫЙ ИТОГ: выводится ТОЛЬКО ПОСЛЕ ЗАВЕРШЕНИЯ ВСЕХ ЦЕЛЕЙ!
        if is_active or not all_terminal:
            self._partial_summary_frame.pack_forget()
        else:
            self._render_terminal_summary(run_status, targets)

        # Отрисовываем отчёт по каждому телефону
        for target in targets:
            device_id = str(target.get("device_id", ""))
            self._render_target_row(target, targets_by_id.get(device_id), snapshot.get("scenario"), is_active)

        return is_active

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

        self._partial_summary_frame.pack(fill=tk.X, pady=(0, 10), before=self._targets_report_container)

        if is_partial:
            msg = (
                f"⚠ ЧАСТИЧНЫЙ ИТОГ ЗАПУСКА: успешно {succeeded_count}, "
                f"сбоев {failed_count}, отменено {cancelled_count} из {total} целей.\n"
                f"Для телефонов со сбоем доступно действие «Повторить только для этого телефона»."
            )
            self._partial_summary_frame.configure(style="Alert.Warning.TFrame")
            self._lbl_partial_summary.configure(
                text=msg, foreground=theme.WARNING, background=theme.WARNING_BG,
            )
            self._lbl_run_status.configure(
                text=f"Завершено: частичный итог ({succeeded_count}/{total} успешно)",
                style="Warning.Surface.TLabel",
            )
        elif succeeded_count == total and total > 0:
            msg = f"✓ Все проверки успешно завершены ({succeeded_count} из {total} устройств готовы)."
            self._partial_summary_frame.configure(style="Alert.Success.TFrame")
            self._lbl_partial_summary.configure(
                text=msg, foreground=theme.SUCCESS, background=theme.SUCCESS_BG,
            )
            self._lbl_run_status.configure(
                text="✓ Все цели успешно проверены",
                style="Success.Surface.TLabel",
            )
        elif failed_count == total and total > 0:
            msg = (
                f"✕ Все проверки завершились сбоем ({failed_count} из {total} устройств).\n"
                f"Подробности по шагам указаны ниже."
            )
            self._partial_summary_frame.configure(style="Alert.Danger.TFrame")
            self._lbl_partial_summary.configure(
                text=msg, foreground=theme.DANGER, background=theme.DANGER_BG,
            )
            self._lbl_run_status.configure(
                text="✕ Сбой проверки на всех целях",
                style="Danger.Surface.TLabel",
            )
        elif cancelled_count == total and total > 0:
            msg = f"⏹ Проверка отменена оператором для всех {total} целей."
            self._partial_summary_frame.configure(style="Recess.Panel.TFrame")
            self._lbl_partial_summary.configure(
                text=msg, foreground=theme.MUTED, background=theme.RECESS,
            )
            self._lbl_run_status.configure(
                text="⏹ Проверка отменена",
                style="Status.Surface.TLabel",
            )
        else:
            msg = f"Итог проверки: успешно {succeeded_count}, сбоев {failed_count}, отменено {cancelled_count}."
            self._partial_summary_frame.configure(style="Recess.Panel.TFrame")
            self._lbl_partial_summary.configure(
                text=msg, foreground=theme.MUTED, background=theme.RECESS,
            )

    def _render_target_row(
        self, target: dict[str, Any], target_info: TargetRow | None, scenario: object, is_run_active: bool,
    ) -> None:
        """Отрисовывает плашку отдельного устройства с результатами и кнопкой повтора."""
        device_id = str(target.get("device_id", ""))
        status = str(target.get("status", "queued")).lower()
        result = target.get("result") or {}

        display_name = target_info.name if target_info and target_info.name else device_id
        model_name = target_info.model if target_info and target_info.model else ""

        row_frame = ttk.Frame(self._targets_report_container, style="Recess.Panel.TFrame", padding=(12, 10))
        row_frame.pack(fill=tk.X, pady=4)

        # Верхняя линия строки: имя устройства, модель, бейдж статуса
        top_line = tk.Frame(row_frame, bg=theme.RECESS)
        top_line.pack(fill=tk.X)

        title_text = f"{display_name}"
        if model_name and model_name != display_name:
            title_text += f" ({model_name})"
        lbl_dev = tk.Label(top_line, text=title_text, font=theme.BOLD_FONT, fg=theme.TEXT, bg=theme.RECESS)
        lbl_dev.pack(side=tk.LEFT)

        status_style, status_text = self._format_status_badge(status)
        status_fg = {
            "Success.TLabel": theme.SUCCESS,
            "Danger.TLabel": theme.DANGER,
            "Warning.TLabel": theme.WARNING,
            "Header.TLabel": theme.TEXT,
        }.get(status_style, theme.MUTED)
        lbl_status = tk.Label(top_line, text=status_text, fg=status_fg, bg=theme.RECESS, font=theme.SMALL_FONT)
        lbl_status.pack(side=tk.RIGHT)

        # Детали шагов и ошибок
        details_frame = tk.Frame(row_frame, bg=theme.RECESS)
        details_frame.pack(fill=tk.X, pady=(6, 0))

        if progress := target.get("progress"):
            step_id = progress["id"]
            title = STEP_LABELS.get(step_id, step_id)
            state = _STEP_PROGRESS.get(progress["status"], progress["status"])
            tk.Label(
                details_frame, text=f"Текущий шаг: {title} · {state}",
                fg=theme.TEXT, bg=theme.RECESS, font=theme.SMALL_FONT, anchor="w",
            ).pack(anchor=tk.W, pady=(0, 3))

        last_ok_step = result.get("last_ok_step")
        step_code = result.get("code")
        failed_step = result.get("step")
        safe_retry = result.get("safe_retry") is True
        steps_list = result.get("steps") or []

        if scenario in {PHONE_DIAGNOSTICS, FULL_DIAGNOSTICS}:
            labels = {
                "succeeded": ("✓", "Готово", theme.SUCCESS),
                "failed": ("✕", "Сбой", theme.DANGER),
                "skipped": ("○", "Не проверено", theme.WARNING),
            }
            for step in steps_list:
                name = STEP_LABELS.get(step.get("id"), step.get("id"))
                icon, state, color = labels.get(step.get("status"), ("·", "Нет результата", theme.MUTED))
                details = step.get("summary")
                text = f"{icon} {name} — {state}"
                if details:
                    text += f" ({details})"
                elif step.get("code"):
                    text += f" — {ERROR_DESCRIPTIONS.get(step['code'], step['code'])}"
                tk.Label(
                    details_frame, text=text, fg=color, bg=theme.RECESS,
                    font=theme.SMALL_FONT, wraplength=680, justify=tk.LEFT, anchor="w",
                ).pack(anchor=tk.W, pady=1)
            tk.Label(
                details_frame, text="Камера, микрофон, динамики и сенсор проверяются вручную.",
                fg=theme.DIM, bg=theme.RECESS, font=theme.SMALL_FONT, wraplength=680, anchor="w",
            ).pack(anchor=tk.W, pady=(6, 0))
        else:
            if steps_list:
                step_icons = {
                    "succeeded": ("✓", theme.SUCCESS),
                    "failed": ("✕", theme.DANGER),
                    "skipped": ("○", theme.MUTED),
                }
                for step in steps_list:
                    sid = str(step.get("id") or "")
                    sname = STEP_LABELS.get(sid, sid or "Шаг")
                    s_status = str(step.get("status") or "").lower()
                    icon, color = step_icons.get(s_status, ("·", theme.MUTED))
                    line = f"{icon} {sname}"
                    if step.get("summary"):
                        line += f" — {step['summary']}"
                    elif step.get("code"):
                        line += f" — {ERROR_DESCRIPTIONS.get(step['code'], step['code'])}"
                    tk.Label(
                        details_frame, text=line, fg=color, bg=theme.RECESS,
                        font=theme.SMALL_FONT, wraplength=680, justify=tk.LEFT, anchor="w",
                    ).pack(anchor=tk.W, pady=1)
            else:
                if last_ok_step:
                    step_name = STEP_LABELS.get(str(last_ok_step), str(last_ok_step))
                    last_ok_text = f"Последний успешный шаг: {step_name}"
                else:
                    last_ok_text = "Последний успешный шаг: —"
                tk.Label(
                    details_frame, text=last_ok_text, fg=theme.MUTED, bg=theme.RECESS,
                    font=theme.SMALL_FONT, anchor="w",
                ).pack(anchor=tk.W)

            version = next(
                (step.get("version") for step in steps_list if step.get("id") == "android_version"),
                None,
            )
            battery = result.get("battery")
            readings = []
            if version:
                readings.append(f"Android {version}")
            if battery is not None:
                readings.append(f"Заряд {battery}%")
            frame = next(
                (step for step in steps_list if step.get("id") == "frame" and step.get("status") == "succeeded"),
                None,
            )
            if frame and "width" in frame and "height" in frame:
                readings.append(f"Кадр {frame['width']}×{frame['height']}")
            if readings:
                tk.Label(
                    details_frame, text=" · ".join(readings), fg=theme.MUTED, bg=theme.RECESS,
                    font=theme.SMALL_FONT, anchor="w",
                ).pack(anchor=tk.W, pady=(4, 0))

        # Причина сбоя
        if status == "failed":
            desc = ERROR_DESCRIPTIONS.get(str(step_code), "Неизвестная ошибка")
            step_name = STEP_LABELS.get(str(failed_step), str(failed_step or "неизвестно"))
            fail_text = f"Причина сбоя: шаг «{step_name}» [{step_code or 'ERR'}] — {desc}"
            tk.Label(
                details_frame, text=fail_text, fg=theme.DANGER, bg=theme.RECESS,
                font=theme.SMALL_FONT, wraplength=680, justify=tk.LEFT, anchor="w",
            ).pack(anchor=tk.W, pady=(4, 0))

        # Действие: Пауза ручного подтверждения или повтор после завершения
        action_line = tk.Frame(row_frame, bg=theme.RECESS)
        action_line.pack(fill=tk.X, pady=(6, 0))

        checkpoint = target.get("warmup_checkpoint") if is_run_active else None
        if isinstance(checkpoint, Mapping):
            msg = str(checkpoint.get("message") or "Требуется действие на телефоне (капча/2FA)")
            tk.Label(
                details_frame,
                text=f"⏸ Пауза: {msg}",
                fg=theme.WARNING,
                bg=theme.RECESS,
                font=theme.SMALL_FONT,
                wraplength=680,
                justify=tk.LEFT,
                anchor="w",
            ).pack(anchor=tk.W, pady=(4, 0))
            if self.on_resume_checkpoint is not None:
                ttk.Button(
                    action_line,
                    text="Продолжить (проверка пройдена)",
                    style="Primary.TButton",
                    command=lambda d=device_id: self.on_resume_checkpoint(d),
                ).pack(side=tk.RIGHT)

        if status == "failed" and step_code == "INPUT_OUTCOME_UNKNOWN" and self.on_reconcile_input is not None and not is_run_active:
            ttk.Button(
                action_line,
                text="Сверил экран — разблокировать USB",
                style="Primary.TButton",
                command=lambda d=device_id: self.on_reconcile_input(d),
            ).pack(side=tk.RIGHT, padx=(6, 0))

        if safe_retry and (status in ("failed", "cancelled")):
            btn_retry = ttk.Button(
                action_line,
                text=f"Повторить только для {display_name}",
                style="Compact.TButton",
                command=lambda d=device_id: self.on_retry(d),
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

    def is_partial_summary_visible(self) -> bool:
        """Возвращает True, если блок частичного итога отображается."""
        return self._partial_summary_frame.winfo_manager() == "pack"

    def get_partial_summary_text(self) -> str:
        """Возвращает текст текущего сообщения частичного итога."""
        return self._lbl_partial_summary.cget("text")
