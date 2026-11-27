"""Detached, per-journal USB scenario execution shared by the GUI and CLI."""

from __future__ import annotations

import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
from time import monotonic, sleep
from uuid import uuid4

from desktop.binaries import find_adb
from desktop.readiness_runtime import ReadinessBusyError, claim_journal_writer, create_usb_runner
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.run_history import get_run
from desktop.run_store import RunStore
from desktop.scenario_registry import SCENARIOS
from desktop.scenario_scope import validate_execution_plan, validate_transport_ids

_ACTIVE = {"queued", "running"}
_POLL_SECONDS = 0.1
_START_TIMEOUT_SECONDS = 20


def _publish(directory: Path, result: dict) -> None:
    pending = directory / "response.tmp"
    try:
        pending.write_text(json.dumps(result), encoding="utf-8")
        pending.replace(directory / "response.json")
    except FileNotFoundError:
        # The requesting process can close after submitting the run.
        pass


def start_run(
    path: str | Path, serials: list[str], *, scenario: str, request_id: str | None = None,
    parent_run_id: str | None = None, adb_path: str | None = None,
    transport_ids: dict[str, str] | None = None, execution_plan: dict | None = None, **parameters,
) -> str:
    """Return the new or existing run ID after the worker claims the journal."""
    definition = SCENARIOS.get(scenario)
    if definition is None:
        raise ValueError("Неизвестный USB-сценарий.")
    params = definition.normalize(parameters)
    request_id = uuid4().hex if request_id is None else request_id
    if not request_id.strip() or len(request_id) > 128:
        raise ValueError("Идентификатор запроса должен содержать от 1 до 128 символов.")
    if not serials or any(not serial or serial != serial.strip() for serial in serials):
        raise ValueError("Укажите точные серийные номера устройств.")
    if len(serials) != len(set(serials)):
        raise ValueError("Серийные номера устройств должны быть уникальны.")
    scope = validate_transport_ids(serials, transport_ids)
    if execution_plan is None:
        execution_plan = {"route": "usb", "excluded": []}
    plan = validate_execution_plan(serials, execution_plan)
    path = Path(path).expanduser().resolve()
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with TemporaryDirectory(prefix="droidhub-scenario-") as temp:
        directory = Path(temp)
        (directory / "request.json").write_text(json.dumps({
            "journal": str(path),
            "scenario": scenario,
            "scenario_version": definition.version,
            "request_id": request_id,
            "parent_run_id": parent_run_id,
            "targets": serials,
            "params": params,
            "transport_ids": scope,
            "execution_plan": plan,
            "adb_path": os.path.abspath(adb_path) if adb_path else None,
        }), encoding="utf-8")
        bundled = getattr(sys, "frozen", False)
        args = ["--scenario-worker"] if bundled else ["-m", "desktop.scenario_worker"]
        env = {**os.environ, "PYINSTALLER_RESET_ENVIRONMENT": "1"} if bundled else None
        process_flags = (
            {"creationflags": subprocess.CREATE_NO_WINDOW | subprocess.CREATE_NEW_PROCESS_GROUP}
            if os.name == "nt" else {"start_new_session": True}
        )
        process = subprocess.Popen(
            [sys.executable, *args, str(directory)], env=env,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            **process_flags,
        )
        Thread(target=process.wait, name="ScenarioWorkerReaper", daemon=True).start()
        response = directory / "response.json"
        deadline = monotonic() + _START_TIMEOUT_SECONDS
        while True:
            try:
                result = json.loads(response.read_text(encoding="utf-8"))
            except FileNotFoundError:
                if process.poll() is not None:
                    # The worker may have published just after this iteration checked the file.
                    if not response.is_file():
                        raise RuntimeError("Не удалось запустить исполнитель сценария.")
                    continue
                if monotonic() >= deadline:
                    raise RuntimeError(f"Исполнитель не ответил. Идентификатор запроса {request_id}.")
                sleep(_POLL_SECONDS)
                continue
            if "error" in result:
                raise RuntimeError(result["error"])
            return result["run_id"]


def worker_main(directory: Path) -> int:
    try:
        request_file = directory / "request.json"
        request = json.loads(request_file.read_text(encoding="utf-8"))
        request_file.unlink(missing_ok=True)
        path, adb_path = request.pop("journal"), request.pop("adb_path")
        definition = SCENARIOS.get(request["scenario"])
        if definition is None or definition.version != request["scenario_version"]:
            raise ValueError("Версия запрошенного сценария недоступна.")
        request["transport_ids"] = validate_transport_ids(request["targets"], request.get("transport_ids"))
        request["execution_plan"] = validate_execution_plan(request["targets"], request.get("execution_plan"))
        _execute(directory, path, adb_path, request)
    except (OSError, RuntimeError, ValueError, sqlite3.Error) as exc:
        # Preserve an acknowledged start even if execution later fails.
        if not (directory / "response.json").exists():
            _publish(directory, {"error": str(exc)})
        return 1
    return 0


def _execute(directory: Path, path: str, adb_path: str | None, request: dict) -> None:
    with RunStore(path) as store:
        try:
            with claim_journal_writer(path, store=store):
                run_id = store.lookup_request(**request)
                if run_id is not None:
                    _publish(directory, {"run_id": run_id})
                    return
                adb = find_adb(adb_path)
                if not adb.found or not adb.path:
                    raise RuntimeError(adb.error or "ADB не найден.")
                probe = USBReadinessProbe(
                    adb.path, transport_ids=request["transport_ids"],
                    adb_server_instance=(request["execution_plan"] or {}).get("adb_server_instance"),
                )
                runner = create_usb_runner(path, store, lambda: probe, writer_held=True)
                try:
                    run_id = runner.start(
                        request["targets"], scenario=request["scenario"], request_id=request["request_id"],
                        parent_run_id=request["parent_run_id"], transport_ids=request["transport_ids"],
                        execution_plan=request["execution_plan"], **request["params"],
                    )
                    _publish(directory, {"run_id": run_id})
                    runner.wait()
                    if runner.last_store_error is not None:
                        store.recover_interrupted_runs()
                finally:
                    runner.close()
        except ReadinessBusyError:
            # A concurrent launcher can own the lock before its run is committed.
            # Retry this read only. A distinct request must never start later by itself.
            deadline = monotonic() + _START_TIMEOUT_SECONDS - 1
            run_id = store.lookup_request(**request)
            while run_id is None and monotonic() < deadline and not store.has_active_scenario():
                try:
                    with claim_journal_writer(path):
                        break
                except ReadinessBusyError:
                    sleep(_POLL_SECONDS)
                run_id = store.lookup_request(**request)
            if run_id is None:
                run_id = store.lookup_request(**request)
            if run_id is None:
                raise
            _publish(directory, {"run_id": run_id})


def read_run(path: str | Path, run_id: str) -> dict | None:
    """Read a live run or reconcile an abandoned one after its writer releases."""
    path = Path(path).expanduser().resolve()
    report = get_run(path, run_id)
    if report and report["status"] in _ACTIVE and report["scenario"] in SCENARIOS:
        try:
            with claim_journal_writer(path), RunStore(str(path)) as store:
                store.recover_interrupted_runs()
        except ReadinessBusyError:
            return report
        return get_run(path, run_id)
    return report


def cancel_run(path: str | Path, run_id: str) -> bool | None:
    """Send cancellation to the owner. A terminal report is unaffected."""
    path = Path(path).expanduser().resolve()
    report = read_run(path, run_id)
    if report is None:
        return None
    if report["status"] not in _ACTIVE or report["scenario"] not in SCENARIOS:
        return False
    with RunStore(str(path)) as store:
        return store.request_cancel(run_id)


def wait_for_run(path: str | Path, run_id: str) -> dict:
    while True:
        report = read_run(path, run_id)
        if report is None:
            raise RuntimeError("Журнал не вернул результаты проверки.")
        if report["status"] not in _ACTIVE:
            return report
        sleep(_POLL_SECONDS)


if __name__ == "__main__":
    sys.exit(worker_main(Path(sys.argv[1])))
