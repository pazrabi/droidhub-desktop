"""Общий запуск USB-сценариев и блокировка журнала для Desktop и CLI."""

from __future__ import annotations

from contextlib import contextmanager, nullcontext
import errno
from collections.abc import Callable
from functools import partial
import os
from pathlib import Path
from uuid import uuid4

from desktop.binaries import find_adb
from desktop.readiness_runner import ReadinessRunner
from desktop.readiness_scenario import PHONE_DIAGNOSTICS, READINESS, USB_DIAGNOSTICS
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.run_store import RunStore
from desktop.scenario_registry import SCENARIOS


class ReadinessBusyError(RuntimeError):
    """A readiness run already owns the journal's writer lock."""


@contextmanager
def claim_journal_writer(path: str | Path, *, store: RunStore | None = None):
    """Hold the OS lock for the duration of a run against this journal."""
    journal_path = Path(path).resolve()
    lock_path = journal_path.with_name(f"{journal_path.name}.lock")
    with claim_file_lock(lock_path):
        if store is not None:
            store.recover_interrupted_runs()
        yield


@contextmanager
def claim_file_lock(lock_path: Path, *, create: bool = True):
    flags = os.O_RDWR | (os.O_CREAT if create else 0)
    fd = os.open(lock_path, flags, 0o600)
    with os.fdopen(fd, "r+b") as handle:
        try:
            if os.name == "nt":
                import msvcrt

                msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl

                fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as exc:
            if exc.errno in {errno.EACCES, errno.EAGAIN, errno.EDEADLK}:
                raise ReadinessBusyError("Другой USB-сценарий уже выполняется.") from exc
            raise
        yield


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
    def check(handler: Callable[..., dict], serial: str, **params) -> dict:
        return handler(probe_factory(), serial, **params)

    acquire_writer = nullcontext if writer_held else partial(claim_journal_writer, path, store=store)
    return ReadinessRunner(
        store,
        acquire_writer=acquire_writer,
        handlers={scenario.id: partial(check, scenario.handler) for scenario in SCENARIOS.values()},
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
