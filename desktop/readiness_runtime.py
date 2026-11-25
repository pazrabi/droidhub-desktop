"""Общий запуск USB-сценариев и блокировка журнала для Desktop и CLI."""

from __future__ import annotations

from contextlib import contextmanager
import errno
from functools import partial
import os
from pathlib import Path
from uuid import uuid4

from desktop.binaries import find_adb
from desktop.readiness_runner import ReadinessRunner
from desktop.phone_diagnostics import run_phone_diagnostics
from desktop.readiness_scenario import PHONE_DIAGNOSTICS, READINESS, USB_DIAGNOSTICS, run_readiness, run_usb_diagnostics
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.run_store import RunStore


class ReadinessBusyError(RuntimeError):
    """A readiness run already owns the journal's writer lock."""


@contextmanager
def claim_journal_writer(path: str | Path, *, store: RunStore | None = None):
    """Hold the OS lock for the duration of a run against this journal."""
    journal_path = Path(path).resolve()
    lock_path = journal_path.with_name(f"{journal_path.name}.lock")
    fd = os.open(lock_path, os.O_RDWR | os.O_CREAT, 0o600)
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
        if store is not None:
            store.recover_interrupted_runs()
        yield


def run_check(path: str | Path, serials: list[str], *, min_battery: int) -> dict:
    return _run_scenario(path, serials, scenario=READINESS, min_battery=min_battery)


def run_diagnostics(path: str | Path, serials: list[str], *, check_frame: bool = False) -> dict:
    return _run_scenario(path, serials, scenario=USB_DIAGNOSTICS, check_frame=check_frame)


def run_full_diagnostics(path: str | Path, serials: list[str]) -> dict:
    return _run_scenario(path, serials, scenario=PHONE_DIAGNOSTICS)


def _run_scenario(path: str | Path, serials: list[str], *, scenario: str, **params) -> dict:
    adb = find_adb()
    if not adb.found or not adb.path:
        raise RuntimeError(adb.error or "ADB не найден.")
    path = Path(path).expanduser().resolve()
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    probe = USBReadinessProbe(adb.path)
    with RunStore(str(path)) as store:
        runner = ReadinessRunner(
            store, partial(run_readiness, probe), acquire_writer=partial(claim_journal_writer, path, store=store),
            check_usb_diagnostics=partial(run_usb_diagnostics, probe),
            check_phone_diagnostics=partial(run_phone_diagnostics, probe),
        )
        try:
            run_id = runner.start(serials, scenario=scenario, request_id=uuid4().hex, **params)
            runner.wait()
            if runner.last_store_error is not None:
                raise RuntimeError("Не удалось сохранить результаты проверки.") from runner.last_store_error
            report = runner.snapshot(run_id)
            if report is None:
                raise RuntimeError("Журнал не вернул результаты проверки.")
            return report
        finally:
            runner.close()
