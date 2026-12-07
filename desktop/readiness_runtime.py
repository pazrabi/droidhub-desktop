"""Общий запуск USB-сценариев и блокировка журнала для Desktop и CLI."""

from __future__ import annotations

from contextlib import contextmanager, nullcontext
from collections.abc import Callable
from functools import partial
from pathlib import Path
from uuid import UUID, uuid4

from desktop.binaries import find_adb
from desktop.device_input import DeviceInputBusyError, claim_device_input
from desktop.input_journal import InputJournalError
from desktop.file_lock import ReadinessBusyError, claim_file_lock
from desktop.readiness_runner import ReadinessRunner
from desktop.readiness_scenario import PHONE_DIAGNOSTICS, READINESS, USB_DIAGNOSTICS
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.run_store import RunStore
from desktop.scenario_registry import SCENARIOS, Scenario
from desktop.settings_check import run_settings_check


@contextmanager
def claim_journal_writer(path: str | Path, *, store: RunStore | None = None):
    """Hold the OS lock for the duration of a run against this journal."""
    journal_path = Path(path).resolve()
    lock_path = journal_path.with_name(f"{journal_path.name}.lock")
    with claim_file_lock(lock_path):
        if store is not None:
            recover_dispatch_owners(path, store)
            if store.dispatch_owners():
                raise ReadinessBusyError("Другой USB-сценарий уже выполняется.")
            store.recover_interrupted_runs()
        yield


def scenario_lease_path(path: str | Path, run_id: str) -> Path:
    journal = Path(path)
    if len(run_id) != 36 or str(UUID(run_id)) != run_id:
        raise ValueError("Некорректный идентификатор задачи в очереди.")
    return journal.with_name(f"{journal.name}.{run_id}.worker-lock")


def recover_dispatch_owners(path: str | Path, store: RunStore) -> None:
    """Settle abandoned executions while holding the admission lock."""
    for run_id in store.dispatch_owners():
        lease = scenario_lease_path(path, run_id)
        try:
            with claim_file_lock(lease, create=False):
                store.recover_interrupted_runs(dispatch_owner=run_id)
        except ReadinessBusyError:
            continue
        except FileNotFoundError:
            store.recover_interrupted_runs(dispatch_owner=run_id)
        try:
            lease.unlink(missing_ok=True)
        except PermissionError:
            pass  # An observer may still have the file open on Windows.


def run_check(path: str | Path, serials: list[str], *, min_battery: int) -> dict:
    return run_usb_scenario(path, serials, scenario=READINESS, min_battery=min_battery)


def run_diagnostics(path: str | Path, serials: list[str], *, check_frame: bool = False) -> dict:
    return run_usb_scenario(path, serials, scenario=USB_DIAGNOSTICS, check_frame=check_frame)


def run_full_diagnostics(path: str | Path, serials: list[str]) -> dict:
    return run_usb_scenario(path, serials, scenario=PHONE_DIAGNOSTICS)


def create_usb_runner(
    path: str | Path, store: RunStore, probe_factory: Callable[[], USBReadinessProbe],
    *, writer_held: bool = False,
) -> ReadinessRunner:
    def check_with_input(handler, probe, serial: str, **params) -> dict:
        is_settings = handler is run_settings_check
        try:
            with claim_device_input(serial, reconcile_action="open_settings" if is_settings else None) as journal:
                legacy_pending = store.has_unsettled_settings_input(serial)
                if legacy_pending and not is_settings:
                    return {"status": "failed", "code": "INPUT_OUTCOME_UNKNOWN", "safe_retry": False}
                if is_settings:
                    params.update(journal=journal, must_reconcile=legacy_pending)
                return handler(probe, serial, **params)
        except InputJournalError:
            return {"status": "failed", "code": "INPUT_OUTCOME_UNKNOWN", "safe_retry": False}
        except DeviceInputBusyError:
            return {"status": "failed", "code": "USB_INPUT_BUSY", "safe_retry": True}

    def check(scenario: Scenario, serial: str, **params) -> dict:
        probe = probe_factory()
        if "usb_input" in scenario.required_capabilities:
            return check_with_input(scenario.handler, probe, serial, **params)
        if params.pop("check_control", False):
            params["control_check"] = partial(check_with_input, run_settings_check, probe, serial)
        return scenario.handler(probe, serial, **params)

    acquire_writer = nullcontext if writer_held else partial(claim_journal_writer, path, store=store)
    return ReadinessRunner(
        store,
        acquire_writer=acquire_writer,
        handlers={scenario.id: partial(check, scenario) for scenario in SCENARIOS.values()},
        cancellation_requested=store.cancellation_requested,
    )


def run_usb_scenario(
    path: str | Path, serials: list[str], *, scenario: str, request_id: str | None = None,
    transport_ids: dict[str, str] | None = None, **params,
) -> dict:
    adb = find_adb()
    if not adb.found or not adb.path:
        raise RuntimeError(adb.error or "ADB не найден.")
    path = Path(path).expanduser().resolve()
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    probe = USBReadinessProbe(adb.path) if transport_ids is None else USBReadinessProbe(adb.path, transport_ids=transport_ids)
    with RunStore(str(path)) as store:
        runner = create_usb_runner(path, store, lambda: probe)
        try:
            try:
                run_id = runner.start(
                    serials, scenario=scenario, request_id=request_id or uuid4().hex,
                    transport_ids=transport_ids, **params,
                )
            except ReadinessBusyError:
                if request_id is None:
                    raise
                definition = SCENARIOS[scenario]
                run_id = store.lookup_request(
                    scenario=scenario, scenario_version=definition.version, request_id=request_id,
                    targets=serials, params=definition.normalize(params), transport_ids=transport_ids,
                )
                if run_id is None:
                    raise
            runner.wait()
            if runner.last_store_error is not None:
                raise RuntimeError("Не удалось сохранить результаты проверки.") from runner.last_store_error
            report = runner.snapshot(run_id)
            if report is None:
                raise RuntimeError("Журнал не вернул результаты проверки.")
            return report
        finally:
            runner.close()
