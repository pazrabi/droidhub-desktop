"""Выбор USB-целей, запуск сценариев, история и повторы."""

from __future__ import annotations

import logging
import sqlite3
import time
import tkinter as tk
from concurrent.futures import Future, ThreadPoolExecutor
from tkinter import messagebox, ttk
from typing import Any
from uuid import uuid4

from desktop.active_scenarios import ScenarioActivity, load_activity
from desktop.active_scenarios_view import ActiveScenariosView
from desktop.device_input import DeviceInputBusyError, claim_device_input, device_input_journal
from desktop.diagnostic_phone_picker import DiagnosticPhonePicker
from desktop.input_journal import InputJournalError
from desktop.google_warmup import (
    GoogleWarmupPlanStore,
    WarmupPlanStoreError,
    dispatch_due_warmup_plans,
    get_warmup_checkpoint,
    mark_warmup_checkpoint_resumed,
)
from desktop.readiness_scenario import (
    FULL_DIAGNOSTICS,
    PHONE_DIAGNOSTICS,
    READINESS,
    USB_DIAGNOSTICS,
)
from desktop.run_history import RunHistoryError, list_runs
from desktop.run_history import get_run as read_saved_run
from desktop.run_history_view import RunHistoryView
from desktop.scenario_registry import SCENARIOS
from desktop.scenario_scope import validate_transport_ids
from desktop.scenario_worker import cancel_run, read_run, start_run
from desktop.script_catalog_view import ScriptCatalogView
from desktop.scripts_view import ScriptsView
from desktop.telegram_notifications import TelegramError, load_destination

logger = logging.getLogger(__name__)

HISTORY_PAGE_SIZE = 50

_LEGACY_DIAGNOSTICS = {"diagnostics", READINESS, USB_DIAGNOSTICS, PHONE_DIAGNOSTICS, "settings_check"}


def _dispatch_warmup_batch(
    journal_path,
    *,
    adb_path: str | None,
    ready_devices: dict[str, tuple[str, str | None]],
    env_overrides_by_serial: dict[str, dict[str, str]] | None = None,
) -> tuple[list[str], dict[str, str]]:
    errors: dict[str, str] = {}
    launched = dispatch_due_warmup_plans(
        journal_path,
        adb_path=adb_path,
        ready_devices=ready_devices,
        env_overrides_by_serial=env_overrides_by_serial,
        errors_out=errors,
    )
    return launched, errors


class ScenarioSection:
    """Выбор USB-целей, запуск сценариев, история и повторы."""

    def _init_scenarios(self) -> None:
        self._scenario_launch_worker = ThreadPoolExecutor(max_workers=1, thread_name_prefix="ScenarioLaunch")
        self._activity_worker = ThreadPoolExecutor(max_workers=1, thread_name_prefix="ScenarioActivity")
        self._activity_future: Future[ScenarioActivity] | None = None
        self._activity_timer: str | None = None
        self._warmup_auto_worker = ThreadPoolExecutor(max_workers=1, thread_name_prefix="WarmupAuto")
        self._warmup_auto_future: Future[tuple[list[str], dict[str, str]]] | None = None
        self._warmup_auto_timer: str | None = None
        self._warmup_auto_errors: dict[str, str] = {}
        self._confirmed_script_scope: tuple[dict[str, str], str | None] | None = None
        self._confirmed_script_exclusions: list[dict[str, str]] = []
        self._readiness_start: Future[str] | None = None
        self._readiness_run: dict | None = None
        self._readiness_poll_timer: str | None = None
        self._history_rows: list[dict] = []
        self._phone_batteries: dict[str, tuple[int, float]] = {}

    def _create_scenario_widgets(self) -> None:
        self.tab_scripts = ttk.Notebook(self.notebook, padding=(18, 10, 18, 10))
        self.notebook.add(self.tab_scripts, text="Скрипты")

        self.active_scenarios_view = ActiveScenariosView(
            self.tab_scripts, on_open=self._open_active_run, on_catalog=self.show_script_catalog,
            on_refresh=self._refresh_activity_now,
            on_run_plan_now=self._run_warmup_plan_now,
            on_toggle_plan_pause=self._toggle_warmup_plan_pause,
            on_cancel_plan=self._cancel_warmup_plan,
        )
        self.tab_scripts.add(self.active_scenarios_view, text="Активные")

        self.script_catalog_view = ScriptCatalogView(
            self.tab_scripts,
            on_open=self._open_script_by_id,
        )
        self.tab_scripts.add(self.script_catalog_view, text="Каталог")

        self.scripts_view = ScriptsView(
            self.tab_scripts,
            on_start_scenario=self._start_usb_scenario,
            on_choose_targets=self._choose_diagnostic_phones,
            on_confirm_scope=self._confirm_script_scope,
            on_cancel=self._cancel_readiness,
            on_retry=self._retry_readiness,
            on_new_run=self._new_readiness_run,
            get_saved_account=self._choose_saved_account,
            on_resume_checkpoint=self._resume_warmup_checkpoint,
            on_reconcile_input=self._reconcile_usb_input,
        )
        self.history_view = RunHistoryView(
            self.tab_scripts,
            on_open=self._open_saved_run,
            on_refresh=self._refresh_run_history,
            on_load_more=self._load_more_run_history,
            on_export=self._export_saved_run,
        )
        self.tab_scripts.add(self.history_view, text="История запусков")
        self.tab_scripts.bind("<<NotebookTabChanged>>", self._on_script_tab_changed)
        if getattr(self, "root", None) is not None:
            self._schedule_warmup_auto_dispatch(3000)

    def _open_script_by_id(self, script_id: str) -> None:
        """Переход на нужный сценарий по его идентификатору из каталога."""
        scenario = FULL_DIAGNOSTICS if script_id in _LEGACY_DIAGNOSTICS else script_id
        if scenario not in SCENARIOS:
            logger.warning("Неизвестный сценарий: %s", script_id)
            return
        if str(self.scripts_view) not in self.tab_scripts.tabs():
            serials, excluded = self.park_view.get_launch_targets_and_excluded()
            self._open_scripts(serials, excluded, scenario=scenario)
            return
        if self._readiness_start is not None:
            self._show_script_workspace(self.scripts_view, self.tab_scripts.tab(self.scripts_view, "text"))
            return
        self._clear_viewed_run()
        self.scripts_view.select_scenario(scenario)
        self._show_script_workspace(self.scripts_view, SCENARIOS[scenario].title)

    def show_script_catalog(self) -> None:
        """Показывает каталог скриптов во вкладке «Скрипты»."""
        if hasattr(self, "script_catalog_view"):
            self.tab_scripts.select(self.script_catalog_view)
            self.notebook.select(self.tab_scripts)
            self.script_catalog_view.show_catalog()

    def _open_scripts(
        self, serials: list[str], excluded: list[dict[str, Any]] | None = None, *, scenario: str = FULL_DIAGNOSTICS,
    ) -> None:
        if excluded is None and hasattr(self, "park_view"):
            excluded = self.park_view.get_last_excluded_targets()
        if self._readiness_start is not None:
            self.notebook.select(self.tab_scripts)
            self.tab_scripts.select(self.scripts_view)
            return
        self._clear_viewed_run()
        self._sync_script_targets(serials, excluded=excluded)
        self.scripts_view.select_scenario(scenario)
        self._show_script_workspace(self.scripts_view, SCENARIOS[scenario].title)

    def _show_script_workspace(self, workspace: ttk.Frame, title: str) -> None:
        if str(workspace) not in self.tab_scripts.tabs():
            self.tab_scripts.add(workspace, text=title)
        else:
            self.tab_scripts.tab(workspace, text=title)
        self.tab_scripts.select(workspace)
        self.notebook.select(self.tab_scripts)
        workspace.focus_set()

    def _show_active_scenarios(self) -> None:
        self.tab_scripts.select(self.active_scenarios_view)
        self.notebook.select(self.tab_scripts)
        self._refresh_activity_now()

    def _on_script_tab_changed(self, _event: tk.Event) -> None:
        selected = self.tab_scripts.select()
        if self.notebook.select() == str(self.tab_scripts) and selected == str(self.active_scenarios_view):
            self._refresh_activity_now()
        else:
            self._stop_activity_poll()
            if selected == str(self.history_view):
                self._refresh_run_history()

    def _stop_activity_poll(self) -> None:
        if self._activity_timer is not None:
            self.root.after_cancel(self._activity_timer)
            self._activity_timer = None

    def _refresh_activity_now(self) -> None:
        self._stop_activity_poll()
        self._poll_activity()
        if self._warmup_auto_future is None:
            self._schedule_warmup_auto_dispatch(250)

    def _poll_activity(self) -> None:
        self._activity_timer = None
        if (self._is_closing or self.notebook.select() != str(self.tab_scripts)
                or self.tab_scripts.select() != str(self.active_scenarios_view)):
            return
        future = self._activity_future
        if future is None:
            self._activity_future = self._activity_worker.submit(load_activity, self._readiness_journal_path())
        elif future.done():
            self._activity_future = None
            try:
                activity = future.result()
            except (RunHistoryError, OSError, RuntimeError, sqlite3.Error) as exc:
                self.active_scenarios_view.set_error(f"Не удалось обновить список. {exc}")
            else:
                serials = {serial for row in activity.rows for serial in row.devices}
                names = {}
                for serial in serials:
                    device = self.preview_grid.get_device(serial)
                    if device is not None:
                        names[serial] = device.name or device.model or serial
                blockers = self._collect_warmup_auto_blockers(activity)
                self.active_scenarios_view.set_activity(activity, names, blockers)
            self._activity_timer = self.root.after(2000, self._poll_activity)
            return
        self._activity_timer = self.root.after(100, self._poll_activity)

    def _open_active_run(self, run_id: str) -> None:
        self._open_saved_run(run_id, on_error=self.active_scenarios_view.set_error)

    def _schedule_warmup_auto_dispatch(self, delay_ms: int = 15000) -> None:
        self._stop_warmup_auto_poll()
        if not self._is_closing and getattr(self, "root", None) is not None:
            self._warmup_auto_timer = self.root.after(delay_ms, self._poll_warmup_auto_dispatch)

    def _trigger_warmup_auto_dispatch(self) -> None:
        if self._is_closing or getattr(self, "root", None) is None or self._warmup_auto_future is not None:
            return
        self._stop_warmup_auto_poll()
        self._poll_warmup_auto_dispatch()

    def _stop_warmup_auto_poll(self) -> None:
        if self._warmup_auto_timer is not None:
            self.root.after_cancel(self._warmup_auto_timer)
            self._warmup_auto_timer = None

    def _collect_warmup_auto_blockers(self, activity: ScenarioActivity) -> dict[str, str]:
        blockers: dict[str, str] = {}
        for row in activity.rows:
            if row.target_days is None or row.paused or not row.auto_continue or row.status in {"running", "queued"}:
                continue
            for serial in row.devices:
                if serial in blockers:
                    continue
                usb_reason = self._scenario_usb_blocker(serial)
                if usb_reason is not None:
                    blockers[serial] = usb_reason
                    continue
                try:
                    if device_input_journal().pending(serial) is not None:
                        blockers[serial] = "USB-ввод заблокирован предыдущим сбоем. Запустите диагностику."
                        continue
                except InputJournalError:
                    pass
                if serial in self._warmup_auto_errors:
                    blockers[serial] = self._warmup_auto_errors[serial]
        return blockers

    def _silent_telegram_env(self) -> dict[str, str] | None:
        try:
            dest = load_destination(allow_prompt=False)
        except TelegramError:
            return None
        return {
            "DROIDHUB_TELEGRAM_BOT_TOKEN": dest.token,
            "DROIDHUB_TELEGRAM_CHAT_ID": dest.chat_id,
        }

    def _collect_ready_usb_devices(self) -> dict[str, tuple[str, str | None]]:
        if self._usb_inventory_state != "ok" or not hasattr(self, "park_view"):
            return {}
        serials = [device.device_id for device in self.park_view.all_devices()]
        if not serials:
            return {}
        connections = self._inspector_usb_connections(serials)
        ready: dict[str, tuple[str, str | None]] = {}
        for serial, (status, transport, instance) in connections.items():
            if status == "ready" and transport is not None and self._scenario_usb_blocker(serial) is None:
                ready[serial] = (transport, instance)
        return ready

    def _poll_warmup_auto_dispatch(self) -> None:
        self._warmup_auto_timer = None
        if self._is_closing:
            return
        future = self._warmup_auto_future
        if future is None:
            ready = self._collect_ready_usb_devices()
            valid_ready: dict[str, tuple[str, str | None]] = {}
            for serial, (transport, instance) in ready.items():
                if instance is None:
                    self._warmup_auto_errors[serial] = "ADB не подтвердил экземпляр USB-сервера."
                else:
                    if self._warmup_auto_errors.get(serial) == "ADB не подтвердил экземпляр USB-сервера.":
                        self._warmup_auto_errors.pop(serial, None)
                    valid_ready[serial] = (transport, instance)
            adb = self.controller.adb_info
            if valid_ready and adb.found:
                tg_env = self._silent_telegram_env()
                env_map = {serial: dict(tg_env) for serial in valid_ready} if tg_env else None
                self._warmup_auto_future = self._warmup_auto_worker.submit(
                    _dispatch_warmup_batch,
                    self._readiness_journal_path(),
                    adb_path=adb.path,
                    ready_devices=valid_ready,
                    env_overrides_by_serial=env_map,
                )
                self._warmup_auto_timer = self.root.after(200, self._poll_warmup_auto_dispatch)
                return
            self._schedule_warmup_auto_dispatch(15000)
            return
        if not future.done():
            self._warmup_auto_timer = self.root.after(200, self._poll_warmup_auto_dispatch)
            return
        self._warmup_auto_future = None
        try:
            launched, errors = future.result()
        except Exception as exc:
            logger.warning("Ошибка автозапуска дневного прогрева: %s", exc)
        else:
            for serial in list(self._warmup_auto_errors):
                if serial not in errors and self._warmup_auto_errors[serial] != "ADB не подтвердил экземпляр USB-сервера.":
                    self._warmup_auto_errors.pop(serial, None)
            self._warmup_auto_errors.update(errors)
            if launched:
                self._refresh_activity_now()
        self._schedule_warmup_auto_dispatch(15000)

    def _run_warmup_plan_now(self, account_id: str, _row) -> None:
        if self._readiness_start is not None or self._readiness_poll_timer is not None:
            self.active_scenarios_view.set_error("Дождитесь завершения текущего запуска сценария.")
            return
        try:
            plan = GoogleWarmupPlanStore().get(account_id)
        except WarmupPlanStoreError as exc:
            self.active_scenarios_view.set_error(str(exc))
            return
        if not plan:
            self.active_scenarios_view.set_error("План прогрева не найден.")
            return
        serial = str(plan["device_id"])
        scope = self._current_script_scope([serial])
        if scope is None:
            reason = self._scenario_usb_blocker(serial)
            self.active_scenarios_view.set_error(
                f"{serial} — {reason}" if reason else f"Телефон {serial} сейчас не готов по USB."
            )
            return
        bindings, instance = scope
        exec_plan: dict[str, Any] = {"route": "usb", "excluded": []}
        if instance is not None:
            exec_plan["adb_server_instance"] = instance
        adb = self.controller.adb_info
        self._sync_script_targets([serial])
        tg_env = self._ensure_telegram_env_for_run("google_warmup", {"tg_notify": bool(plan.get("tg_notify", True))})
        extra_kw: dict[str, Any] = {"env_overrides": tg_env} if tg_env else {}
        self._readiness_start = self._scenario_launch_worker.submit(
            start_run,
            self._readiness_journal_path(),
            [serial],
            scenario="google_warmup",
            request_id=uuid4().hex,
            adb_path=adb.path if adb.found else None,
            transport_ids=bindings,
            execution_plan=exec_plan,
            account_entry_id=account_id,
            region=str(plan.get("region") or "US"),
            target_days=int(plan.get("target_days") or 7),
            auth_route=str(plan.get("auth_route") or "android_settings"),
            strict_env=bool(plan.get("strict_env", True)),
            force_session=True,
            tg_notify=bool(plan.get("tg_notify", True)),
            **extra_kw,
        )
        self.scripts_view.select_scenario("google_warmup")
        self._show_script_workspace(self.scripts_view, SCENARIOS["google_warmup"].title)
        self.scripts_view.set_launch_pending(True)
        self._finish_readiness_start()

    def _toggle_warmup_plan_pause(self, account_id: str, row) -> None:
        was_paused = bool(row.paused)
        try:
            GoogleWarmupPlanStore().set_paused(account_id, paused=not was_paused)
        except WarmupPlanStoreError as exc:
            self.active_scenarios_view.set_error(str(exc))
            return
        self._refresh_activity_now()
        if was_paused:
            self._trigger_warmup_auto_dispatch()

    def _cancel_warmup_plan(self, account_id: str, row) -> None:
        if not messagebox.askyesno(
            "Завершение плана",
            f"Завершить многодневный прогрев ({row.completed_days} из {row.target_days} дн.)?",
            parent=self.root,
        ):
            return
        try:
            GoogleWarmupPlanStore().cancel_plan(account_id)
        except WarmupPlanStoreError as exc:
            self.active_scenarios_view.set_error(str(exc))
            return
        self._refresh_activity_now()

    def _choose_diagnostic_phones(self) -> None:
        dialog = tk.Toplevel(self.root)
        dialog.title("Телефоны для диагностики")
        dialog.transient(self.root)
        self._open_dialogs.append(dialog)
        dialog.bind("<Destroy>", lambda event: self._on_dialog_destroy(event, dialog))
        phones = []
        for device in self._link_usb_devices:
            serial = device.serial
            if self._scenario_usb_blocker(serial) is not None:
                continue
            row = self.preview_grid.get_device(serial)
            label = (row.name or row.model or serial) if row else serial
            phones.append((serial, f"{label} · {serial}" if label != serial else serial))

        def apply(targets: list[str]) -> None:
            self._sync_script_targets(targets)
            dialog.destroy()

        picker = DiagnosticPhonePicker(
            dialog, phones,
            selected_ids=[row["device_id"] for row in self.scripts_view.get_targets()],
            on_apply=apply,
            on_cancel=dialog.destroy,
            padding=10,
        )
        picker.pack(fill=tk.BOTH, expand=True)
        dialog.bind("<Escape>", lambda _event: picker.cancel())

    def _refresh_run_history(self) -> None:
        self._load_run_history_page()

    def _load_more_run_history(self) -> None:
        if self._history_rows:
            last = self._history_rows[-1]
            self._load_run_history_page((last["created_at"], last["run_id"]))

    def _load_run_history_page(self, before: tuple[int, str] | None = None) -> None:
        try:
            rows = list_runs(self._readiness_journal_path(), limit=HISTORY_PAGE_SIZE + 1, before=before)
        except RunHistoryError as exc:
            self.history_view.set_error(str(exc))
            return
        if before is None:
            self._history_rows = []
        self._history_rows.extend(rows[:HISTORY_PAGE_SIZE])
        self.history_view.set_runs(self._history_rows, has_more=len(rows) > HISTORY_PAGE_SIZE)

    def _open_saved_run(self, run_id: str, *, on_error=None) -> None:
        show_error = on_error or self.history_view.set_error
        if self._readiness_start is not None:
            show_error("Дождитесь записи запуска в журнал.")
            return
        try:
            report = read_run(self._readiness_journal_path(), run_id)
        except (RunHistoryError, OSError, RuntimeError, sqlite3.Error) as exc:
            show_error(str(exc))
            return
        if report is None:
            show_error("Сохранённый запуск не найден.")
            return
        self._stop_readiness_poll()
        self._readiness_run = report
        self.scripts_view.set_run(report)
        scenario = report["scenario"]
        catalog_id = FULL_DIAGNOSTICS if scenario in _LEGACY_DIAGNOSTICS or scenario not in SCENARIOS else scenario
        self.scripts_view.select_scenario(catalog_id)
        self._show_script_workspace(self.scripts_view, SCENARIOS[catalog_id].title)
        if report["status"] in {"queued", "running"} and scenario in SCENARIOS:
            self._poll_readiness(run_id)

    def _stop_readiness_poll(self) -> None:
        if self._readiness_poll_timer is not None:
            self.root.after_cancel(self._readiness_poll_timer)
            self._readiness_poll_timer = None

    def _new_readiness_run(self) -> None:
        if self._readiness_start is not None:
            return
        self._clear_viewed_run()
        self.show_script_catalog()

    def _clear_viewed_run(self) -> None:
        self._stop_readiness_poll()
        self._readiness_run = None
        self._confirmed_script_scope = None
        self._confirmed_script_exclusions = []
        self.scripts_view.confirm_scope(False)
        self.scripts_view.set_run(None)
        self._refresh_phone_card()

    def _readiness_journal_path(self):
        return self._storage_dir() / "script-runs.sqlite3"

    def _sync_script_targets(
        self, serials: list[str], excluded: list[dict[str, Any]] | None = None,
    ) -> None:
        if self._readiness_poll_timer is not None:
            return
        rows = {row.device_id: row for row in self.park_view.all_devices()}
        ready_ids = set()
        excluded_rows = list(excluded or ())
        for serial in serials:
            row = rows.get(serial)
            reason = self._scenario_usb_blocker(serial)
            if reason is None and row is not None:
                ready_ids.add(serial)
            else:
                excluded_rows.append({
                    "device_id": serial,
                    "name": (row.name or row.model or serial) if row is not None else serial,
                    "reason": reason or "Телефон отсутствует в списке устройств.",
                })
        self.scripts_view.set_targets(
            [row for serial, row in rows.items() if serial in ready_ids], excluded=excluded_rows,
        )

    def _recheck_scenario_targets(self) -> None:
        # Если открыта форма подтверждения до старта, отслеживаем потерю готовности целями
        if self._readiness_poll_timer is None and hasattr(self, "scripts_view"):
            if self.scripts_view.is_scope_confirmed():
                scope = self._confirmed_script_scope
                if scope is None or self._current_script_scope(list(scope[0])) != scope:
                    self.scripts_view.confirm_scope(False, warning="USB-подключение изменилось. Подтвердите область заново.")
            for target in self.scripts_view.get_targets():
                serial = target["device_id"]
                reason = self._scenario_usb_blocker(serial)
                if reason is not None:
                    self.scripts_view.handle_target_lost_readiness(serial, reason)

    def _current_script_scope(self, serials: list[str]) -> tuple[dict[str, str], str | None] | None:
        if not serials or any(self._scenario_usb_blocker(serial) is not None for serial in serials):
            return None
        connections = self._inspector_usb_connections(serials)
        ready = {
            serial: transport for serial, (status, transport, _) in connections.items()
            if status == "ready" and transport is not None
        }
        try:
            bindings = validate_transport_ids(serials, ready)
        except ValueError:
            return None
        instances = {instance for _, _, instance in connections.values()}
        if bindings is None or len(instances) != 1:
            return None
        return bindings, instances.pop()

    def _confirm_script_scope(self, serials: list[str]) -> str | None:
        self._confirmed_script_scope = self._current_script_scope(serials)
        if self._confirmed_script_scope is None:
            for serial in serials:
                reason = self._scenario_usb_blocker(serial)
                if reason is not None:
                    return f"{serial} — {reason}"
            return "Сессии целей относятся к разным экземплярам ADB. Обновите список телефонов."
        self._confirmed_script_exclusions = [
            {"device_id": row["device_id"], "reason": row["reason"]}
            for row in self.scripts_view.get_excluded_targets()
        ]
        return None

    def _ensure_telegram_env_for_run(self, scenario: str, params: dict[str, Any]) -> dict[str, str] | None:
        if scenario != "google_warmup" or not params.get("tg_notify", True):
            return None
        try:
            load_destination(allow_prompt=False)
            return None
        except TelegramError as exc:
            msg = str(exc)
            if "Связке ключей" not in msg and "разрешение" not in msg:
                logger.warning("Telegram-уведомления недоступны при запуске: %s", msg)
                return None
        try:
            dest = load_destination(allow_prompt=True)
        except TelegramError as exc:
            logger.warning("Доступ к Telegram в Связке ключей не предоставлен: %s", exc)
            return None
        try:
            load_destination(allow_prompt=False)
            return None
        except TelegramError:
            return {
                "DROIDHUB_TELEGRAM_BOT_TOKEN": dest.token,
                "DROIDHUB_TELEGRAM_CHAT_ID": dest.chat_id,
            }

    def _start_usb_scenario(
        self, serials: list[str], *, scenario: str, parent_run_id: str | None = None,
        transport_ids: dict[str, str] | None = None, adb_server_instance: str | None = None, **params,
    ) -> None:
        if self._readiness_poll_timer is not None:
            return
        scope = (transport_ids, adb_server_instance) if transport_ids is not None else None
        excluded = []
        if parent_run_id is None and self.scripts_view.is_scope_confirmed():
            scope = self._confirmed_script_scope
            excluded = self._confirmed_script_exclusions
        if scope is None or scope != self._current_script_scope(serials):
            self.scripts_view.confirm_scope(False, warning="Подтвердите область запуска с текущими USB-подключениями.")
            return
        bindings, instance = scope
        plan = {"route": "usb", "excluded": excluded}
        if instance is not None:
            plan["adb_server_instance"] = instance
        adb = self.controller.adb_info
        tg_env = self._ensure_telegram_env_for_run(scenario, params)
        launch_kwargs = {**params, "env_overrides": tg_env} if tg_env else params
        self._readiness_start = self._scenario_launch_worker.submit(
            start_run, self._readiness_journal_path(), serials,
            scenario=scenario, request_id=uuid4().hex, parent_run_id=parent_run_id,
            adb_path=adb.path if adb.found else None, transport_ids=bindings,
            execution_plan=plan, **launch_kwargs,
        )
        self._confirmed_script_scope = None
        self._confirmed_script_exclusions = []
        self.scripts_view.confirm_scope(False)
        self.scripts_view.set_launch_pending(True)
        self._finish_readiness_start()

    def _finish_readiness_start(self) -> None:
        self._readiness_poll_timer = None
        future = self._readiness_start
        if self._is_closing or future is None:
            return
        if not future.done():
            self._readiness_poll_timer = self.root.after(75, self._finish_readiness_start)
            return
        self._readiness_start = None
        self.scripts_view.set_launch_pending(False)
        try:
            run_id = future.result()
        except (OSError, sqlite3.Error, ValueError, RuntimeError) as exc:
            self._show_readiness_error(exc)
            return
        self._poll_readiness(run_id)

    def _show_readiness_error(self, error: Exception) -> None:
        messagebox.showerror("Сценарии USB", str(error), parent=self.root)

    def _poll_readiness(self, run_id: str) -> None:
        self._readiness_poll_timer = None
        if self._is_closing:
            return
        try:
            snapshot = read_run(self._readiness_journal_path(), run_id)
        except (OSError, RunHistoryError, RuntimeError, sqlite3.Error) as exc:
            self._readiness_run = None
            self.scripts_view.set_run(None)
            self._refresh_phone_card()
            self._show_readiness_error(exc)
            return
        if snapshot and snapshot.get("scenario") == "google_warmup" and snapshot["status"] in {"queued", "running"}:
            enriched_targets = []
            has_cp = False
            for target in snapshot.get("targets", []):
                cp = get_warmup_checkpoint(target["device_id"])
                if cp is not None:
                    has_cp = True
                    enriched_targets.append({**target, "warmup_checkpoint": cp})
                else:
                    enriched_targets.append(target)
            if has_cp:
                snapshot = {**snapshot, "targets": enriched_targets}
        if snapshot != self._readiness_run:
            previous_targets = {
                target["device_id"]: target for target in (self._readiness_run or {}).get("targets", [])
            }
            bindings = (snapshot or {}).get("transport_ids") or {}
            instance = ((snapshot or {}).get("execution_plan") or {}).get("adb_server_instance")
            for target in (snapshot or {}).get("targets", []):
                serial = target["device_id"]
                level = (target.get("result") or {}).get("battery")
                if target != previous_targets.get(serial) and type(level) is int and 0 <= level <= 100:
                    transport = bindings.get(serial)
                    matches = (
                        self._usb_inventory_state == "ok" and transport is not None
                        and self._current_script_scope([serial]) == ({serial: transport}, instance)
                    )
                    measured_at = time.monotonic() if matches else 0.0
                    self._phone_batteries[serial] = (level, measured_at)
            self._readiness_run = snapshot
            self.scripts_view.set_run(snapshot)
            self._refresh_phone_card()
        if snapshot and snapshot["status"] in {"queued", "running"}:
            self._readiness_poll_timer = self.root.after(125, self._poll_readiness, run_id)

    def _resume_warmup_checkpoint(self, serial: str) -> None:
        mark_warmup_checkpoint_resumed(serial)

    def _reconcile_usb_input(self, serial: str) -> None:
        try:
            pending = device_input_journal().pending(serial)
        except InputJournalError as exc:
            self._show_readiness_error(exc)
            return
        if pending is None:
            messagebox.showinfo(
                "Сверка USB-ввода",
                f"На телефоне {serial} нет зависших USB-команд. Можно запускать сценарии.",
                parent=self.root,
            )
            return
        confirmed = messagebox.askyesno(
            "Разблокировка USB-ввода",
            (
                f"На телефоне {serial} осталась неподтверждённая USB-команда «{pending.action}» "
                f"(ID: {pending.id[:12]}…).\n\n"
                "Вы проверили экран телефона и подтверждаете снятие блокировки USB-ввода?"
            ),
            parent=self.root,
        )
        if not confirmed:
            return
        try:
            with claim_device_input(serial, reconcile_action=pending.action) as owner:
                owner.finish(serial, pending, "reconciled")
        except (DeviceInputBusyError, InputJournalError) as exc:
            self._show_readiness_error(exc)
            return
        messagebox.showinfo(
            "USB-ввод разблокирован",
            f"Блокировка для {serial} снята. Теперь можно запустить сценарий.",
            parent=self.root,
        )
        self._refresh_phone_card()

    def _cancel_readiness(self) -> None:
        if self._readiness_run:
            try:
                cancel_run(self._readiness_journal_path(), self._readiness_run["run_id"])
            except (OSError, RunHistoryError, RuntimeError, sqlite3.Error) as exc:
                self._show_readiness_error(exc)

    def _retry_readiness(self, serial: str) -> None:
        run = self._readiness_run
        if not run or self._readiness_poll_timer is not None:
            return
        for target in run["targets"]:
            if target["device_id"] == serial and target["status"] in {"failed", "cancelled"}:
                if (target.get("result") or {}).get("safe_retry") is True:
                    definition = SCENARIOS.get(run.get("scenario"))
                    if definition is None or run.get("scenario_version", definition.version) != definition.version:
                        self._show_readiness_error(ValueError("Версия сохранённого сценария недоступна."))
                        return
                    original = run.get("transport_ids", {}).get(serial)
                    self._start_usb_scenario(
                        [serial], scenario=definition.id, parent_run_id=run["run_id"],
                        transport_ids={serial: original} if original else None,
                        adb_server_instance=(run.get("execution_plan") or {}).get("adb_server_instance"),
                        **run["params"],
                    )
                return

    def _export_saved_run(self, run_id: str) -> None:
        try:
            report = read_saved_run(self._readiness_journal_path(), run_id)
        except RunHistoryError as exc:
            self.history_view.set_error(str(exc))
            return
        if report is None:
            self.history_view.set_error("Сохранённый запуск не найден.")
            return
        self._preview_support_report(parent=self.root, run=report)
