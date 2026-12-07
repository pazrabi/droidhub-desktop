"""Выполняет USB-сценарии в фоне и записывает результаты целей."""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from contextlib import AbstractContextManager, ExitStack, nullcontext
from functools import partial
from sqlite3 import Error as SQLiteError
from threading import Event, Lock, Thread
from typing import Callable

from desktop.readiness_scenario import PHONE_DIAGNOSTICS, PROBE_FAILED, READINESS, USB_DIAGNOSTICS
from desktop.run_store import RunStore
from desktop.scenario_registry import SCENARIOS


TARGET_WORKERS = 2


class ReadinessRunner:
    def __init__(
        self, store: RunStore, check_target=None,
        *, acquire_writer: Callable[[], AbstractContextManager] = nullcontext,
        check_usb_diagnostics: Callable[..., dict] | None = None,
        check_phone_diagnostics: Callable[..., dict] | None = None,
        handlers: dict[str, Callable[..., dict]] | None = None,
        cancellation_requested: Callable[[str], bool] | None = None,
    ) -> None:
        self._store = store
        self._record_steps = handlers is not None
        self._handlers = dict(handlers) if handlers is not None else {
            READINESS: check_target,
            USB_DIAGNOSTICS: check_usb_diagnostics,
            PHONE_DIAGNOSTICS: check_phone_diagnostics,
        }
        self._acquire_writer = acquire_writer
        self._cancellation_requested = cancellation_requested
        self._lock = Lock()
        self._closed = False
        self._done = Event()
        self._done.set()
        self._active_id: str | None = None
        self._cancel = Event()
        self._last_store_error: Exception | None = None

    @property
    def last_store_error(self) -> Exception | None:
        with self._lock:
            return self._last_store_error

    def start(
        self, target_ids: list[str], *, request_id: str, parent_run_id: str | None = None,
        scenario: str = READINESS, transport_ids: dict[str, str] | None = None,
        execution_plan: dict | None = None, **parameters,
    ) -> str:
        definition = SCENARIOS.get(scenario)
        if definition is None:
            raise ValueError("Неизвестный USB-сценарий.")
        handler = self._handlers.get(scenario)
        if handler is None:
            raise ValueError(f"Исполнитель сценария «{definition.title}» не настроен.")
        definition.validate_targets(target_ids)
        params = definition.normalize(parameters)
        definition.validate_execution_scope(transport_ids, execution_plan, params)
        check = partial(handler, **params)
        request = {
            "scenario": scenario, "request_id": request_id, "targets": target_ids,
            "params": params, "parent_run_id": parent_run_id, "scenario_version": definition.version,
            "transport_ids": transport_ids, "execution_plan": execution_plan,
        }
        with self._lock, ExitStack() as stack:
            if self._closed:
                raise RuntimeError("Проверку сейчас запустить нельзя.")
            if self._active_id is not None:
                existing = self._store.lookup_request(**request)
                if existing is not None:
                    return existing
                raise RuntimeError("Проверку сейчас запустить нельзя.")
            stack.enter_context(self._acquire_writer())
            run_id = self._store.create_run(**request)
            snapshot = self._store.get_run(run_id)
            if snapshot is None:
                raise RuntimeError("Журнал не вернул созданную проверку.")
            pending = [row["device_id"] for row in snapshot["targets"] if row["status"] == "queued"]
            if pending:
                self._last_store_error = None
                self._cancel.clear()
                writer = stack.pop_all()
                done = Event()
                worker = Thread(
                    target=self._run, args=(run_id, pending, check, writer, done),
                    name="UsbScenarioRun", daemon=True,
                )
                try:
                    worker.start()
                except BaseException:
                    writer.close()
                    raise
                self._done = done
                self._active_id = run_id
            return run_id

    def cancel(self, run_id: str) -> bool:
        with self._lock:
            if run_id != self._active_id:
                return False
            self._cancel.set()
            return True

    def snapshot(self, run_id: str) -> dict | None:
        return self._store.get_run(run_id)

    def is_active(self, run_id: str) -> bool:
        with self._lock:
            return self._active_id == run_id

    def close(self) -> None:
        with self._lock:
            self._closed = True
            self._cancel.set()
        self.wait()

    def wait(self) -> None:
        with self._lock:
            done = self._done
        done.wait()

    def _run(
        self, run_id: str, targets: list[str], check: Callable[..., dict], writer: ExitStack, done: Event,
    ) -> None:
        error = None
        try:
            with ThreadPoolExecutor(max_workers=TARGET_WORKERS, thread_name_prefix="UsbScenarioTarget") as pool:
                futures = [pool.submit(self._run_target, run_id, device_id, check) for device_id in targets]
                for future in futures:
                    try:
                        future.result()
                    except Exception as exc:
                        if error is None:
                            error = exc
        finally:
            with self._lock:
                try:
                    writer.close()
                finally:
                    self._last_store_error = error
                    self._active_id = None
                    done.set()

    def _run_target(self, run_id: str, device_id: str, check: Callable[..., dict]) -> None:
        def cancelled() -> bool:
            return self._cancel.is_set() or (
                self._cancellation_requested is not None and self._cancellation_requested(run_id)
            )

        if cancelled():
            result = {"status": "cancelled", "safe_retry": True}
        else:
            try:
                progress = {"on_step": partial(self._store.record_step, run_id, device_id)} if self._record_steps else {}
                result = check(device_id, cancelled=cancelled, **progress)
            except SQLiteError:
                raise
            except Exception:
                result = {"status": "failed", "code": PROBE_FAILED, "safe_retry": True}
        self._store.record_target(run_id, device_id, result)
