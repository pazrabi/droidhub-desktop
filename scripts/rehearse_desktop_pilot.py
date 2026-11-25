#!/usr/bin/env python3
"""Deterministic hardware-free acceptance rehearsal for DroidHub Desktop Pilot.

Exercises the real PilotRecorder state machine, RunStore SQLite journal,
desktop_pilot_soak_report, and audit_desktop_pilot_journal over a virtual
8-hour clock without touching physical ADB, external network, or Desktop UI.

All outputs are loudly marked as synthetic (synthetic=true, hardware_evidence=false).
"""

from __future__ import annotations

import argparse
from concurrent.futures import Future
import json
import os
from pathlib import Path
import sys
from typing import Any, Sequence
from unittest import mock

_PROJECT_ROOT = Path(__file__).resolve().parent.parent
if str(_PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(_PROJECT_ROOT))


from desktop.readiness_scenario import USB_DIAGNOSTICS  # noqa: E402
from desktop.run_store import RunStore  # noqa: E402
from scripts import record_desktop_pilot as rdp  # noqa: E402
from scripts.audit_desktop_pilot_journal import audit as audit_journal  # noqa: E402
from scripts.desktop_pilot_soak_report import (  # noqa: E402
    DEFAULT_WARMUP_SEC,
    parse_soak_file,
)

ALLOWED_DEVICE_COUNTS = (1, 2, 20)
VIRTUAL_DURATION_SEC = 8.0 * 3600.0  # 28800.0s
SYNTHETIC_RUNS_LIMIT = 110
SYNTHETIC_CYCLES_COUNT = 22
SYNTHETIC_SAMPLE_INTERVAL_SEC = 60.0
SYNTHETIC_POLL_INTERVAL_SEC = 10.0
SYNTHETIC_DESKTOP_PID = 999999
SYNTHETIC_START_TIME = 12345.0

SYNTHETIC_BANNER = (
    "SYNTHETIC HARDWARE-FREE REHEARSAL (synthetic=true, hardware_evidence=false): "
    "No physical ADB, external network, or Desktop process was used. "
    "Measures PilotRecorder, RunStore, soak report, and SQLite audit logic only."
)


class VirtualClock:
    """Deterministic virtual clock replacing module time in PilotRecorder."""

    def __init__(self, initial_mono: float = 1000.0, initial_wall: float = 1_700_000_000.0) -> None:
        self._mono = float(initial_mono)
        self._wall = float(initial_wall)

    def monotonic(self) -> float:
        return self._mono

    def time(self) -> float:
        return self._wall

    def sleep(self, seconds: float) -> None:
        step = max(0.0, float(seconds))
        self._mono += step
        self._wall += step


class InlineExecutor:
    """Synchronous executor returning an already-completed Future."""

    def __init__(self, *_args: Any, **_kwargs: Any) -> None:
        pass

    def submit(self, fn: Any, *args: Any, **kwargs: Any) -> Future[Any]:
        fut: Future[Any] = Future()
        try:
            fut.set_result(fn(*args, **kwargs))
        except BaseException as exc:
            fut.set_exception(exc)
        return fut

    def shutdown(self, wait: bool = True) -> None:  # noqa: ARG002
        return None


class SyntheticRecorder(rdp.PilotRecorder):
    def emit_record(self, data: dict[str, Any]) -> None:
        super().emit_record({**data, "synthetic": True})


def make_synthetic_devices(count: int) -> list[str]:
    """Generate clearly synthetic device serials."""
    return [f"SYNTHETIC-DEVICE-{i:02d}" for i in range(1, count + 1)]


def run_rehearsal(devices_count: int, output_dir: Path | str) -> dict[str, Any]:
    """Run deterministic hardware-free acceptance rehearsal into a new directory."""
    if devices_count not in ALLOWED_DEVICE_COUNTS:
        raise ValueError(f"--devices must be one of {ALLOWED_DEVICE_COUNTS}, got {devices_count}")

    out_path = Path(output_dir)
    out_path.mkdir(mode=0o700)

    jsonl_path = out_path / "synthetic_pilot.jsonl"
    db_path = out_path / "synthetic_runs.sqlite3"
    soak_report_path = out_path / "synthetic_soak_report.json"
    rehearsal_report_path = out_path / "synthetic_rehearsal_report.json"

    devices = make_synthetic_devices(devices_count)
    track_device = devices[0]

    clock = VirtualClock()
    start_mono = clock.monotonic()
    run_counter = 0

    def synthetic_run_diagnostics(
        target_db_path: Path | str,
        serials: list[str],
        *,
        check_frame: bool = False,
    ) -> dict[str, Any]:
        nonlocal run_counter
        run_counter += 1
        request_id = f"synthetic-req-{run_counter:04d}"
        with RunStore(str(target_db_path)) as store:
            run_id = store.create_run(
                scenario=USB_DIAGNOSTICS,
                request_id=request_id,
                targets=list(serials),
                params={
                    "min_battery": 20,
                    "parallel": True,
                    "route": "usb",
                    "check_frame": check_frame,
                },
            )
            for dev_id in serials:
                connected = dev_id != track_device or synthetic_check_usb(dev_id).is_connected
                store.record_target(
                    run_id,
                    dev_id,
                    {
                        "status": "succeeded" if connected else "failed",
                        "device_id": dev_id,
                        **({"step": "ready"} if connected else {"code": "USB_DISCONNECTED"}),
                        "route": "usb",
                    },
                )
            snapshot = store.get_run(run_id)
        assert snapshot is not None
        return snapshot

    def synthetic_get_run(target_db_path: Path | str, run_id: str) -> dict[str, Any] | None:
        with RunStore(str(target_db_path)) as store:
            return store.get_run(run_id)

    def synthetic_check_usb(serial: str) -> rdp.UsbPollResult:
        if serial != track_device:
            raise AssertionError(
                f"Expected only tracked serial {track_device!r}, got {serial!r}"
            )
        elapsed = clock.monotonic() - start_mono
        # 22 disconnect/reconnect windows of 60s every 1200s starting at t=600s
        for idx in range(SYNTHETIC_CYCLES_COUNT):
            disc_start = 600.0 + idx * 1200.0
            disc_end = disc_start + 60.0
            if disc_start <= elapsed < disc_end:
                return rdp.UsbPollResult(is_reliable=True, is_connected=False)
        return rdp.UsbPollResult(is_reliable=True, is_connected=True)

    def synthetic_get_rss(_pid: int) -> float:
        elapsed = clock.monotonic() - start_mono
        progress = min(1.0, max(0.0, elapsed / VIRTUAL_DURATION_SEC))
        # Bounded ~4% RSS growth well under the 20% acceptance threshold
        return round(150.0 + 6.0 * progress, 2)

    with (
        mock.patch.object(rdp, "time", clock),
        mock.patch("desktop.run_store.time", clock),
        mock.patch.object(rdp, "ThreadPoolExecutor", InlineExecutor),
        mock.patch.object(rdp, "get_process_start_time", return_value=SYNTHETIC_START_TIME),
        mock.patch.object(rdp, "get_process_children_pids", return_value=[]),
    ):
        rdp.validate_database_path(db_path, jsonl_path)
        rdp.validate_output_path(jsonl_path, db_path)
        rdp.reserve_sqlite_database(db_path)

        fd = os.open(jsonl_path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as out_file:
            recorder = SyntheticRecorder(
                out_file,
                db_path=db_path,
                devices=devices,
                track_device=track_device,
                desktop_pid=SYNTHETIC_DESKTOP_PID,
                is_long=True,
                runs_limit=SYNTHETIC_RUNS_LIMIT,
                max_duration_sec=VIRTUAL_DURATION_SEC,
                sample_interval=SYNTHETIC_SAMPLE_INTERVAL_SEC,
                poll_interval=SYNTHETIC_POLL_INTERVAL_SEC,
                desktop_shutdown_timeout=60.0,
                wait_desktop_exit=True,
                run_diagnostics_fn=synthetic_run_diagnostics,
                get_run_fn=synthetic_get_run,
                check_usb_fn=synthetic_check_usb,
                get_rss_fn=synthetic_get_rss,
                is_alive_fn=lambda _pid: True,
                get_children_fn=lambda _pid: 0,
                get_exit_code_fn=lambda _pid: 0,
                validate_db=False,
                reserve_db_on_start=False,
            )
            recorder_summary = recorder.run()

    soak_report = parse_soak_file(jsonl_path, warmup_sec=DEFAULT_WARMUP_SEC)
    soak_dict = soak_report.to_dict()
    soak_dict["hardware_evidence"] = False
    soak_dict["measured_scope"] = "logic_only"
    soak_dict["notice"] = SYNTHETIC_BANNER
    soak_report_path.write_text(
        json.dumps(soak_dict, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )

    audit_exit_code, audit_result = audit_journal(str(jsonl_path), str(db_path))
    audit_result["synthetic"] = True
    audit_result["hardware_evidence"] = False

    simulated_thresholds_passed = (
        soak_report.synthetic
        and soak_report.status == "pass"
        and soak_report.thresholds_summary.all_thresholds_passed
    )
    sqlite_audit_matched = (audit_exit_code == 0 and audit_result.get("match") is True)
    overall_passed = simulated_thresholds_passed and sqlite_audit_matched

    rehearsal_report: dict[str, Any] = {
        "synthetic": True,
        "hardware_evidence": False,
        "measured_scope": "logic_only",
        "notice": SYNTHETIC_BANNER,
        "status": "pass" if overall_passed else "fail",
        "devices_count": devices_count,
        "synthetic_devices": devices,
        "tracked_synthetic_device": track_device,
        "virtual_clock": {
            "virtual_duration_sec": VIRTUAL_DURATION_SEC,
            "virtual_duration_hours": VIRTUAL_DURATION_SEC / 3600.0,
            "timestamps_are_synthetic": True,
        },
        "artifacts": {
            "output_dir": str(out_path),
            "jsonl": str(jsonl_path),
            "sqlite": str(db_path),
            "soak_report": str(soak_report_path),
            "rehearsal_report": str(rehearsal_report_path),
        },
        "reconciliation": {
            "simulated_thresholds_passed": simulated_thresholds_passed,
            "sqlite_audit_matched": sqlite_audit_matched,
            "runs_in_jsonl": audit_result["counts"]["events"]["total"],
            "runs_in_sqlite": audit_result["counts"]["snapshot"]["total"],
        },
        "recorder_summary": recorder_summary,
        "soak_report": soak_dict,
        "sqlite_audit": audit_result,
    }

    rehearsal_report_path.write_text(
        json.dumps(rehearsal_report, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    return rehearsal_report


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Deterministic hardware-free acceptance rehearsal for DroidHub Desktop Pilot.",
    )
    parser.add_argument(
        "--devices",
        type=int,
        choices=ALLOWED_DEVICE_COUNTS,
        required=True,
        help="Synthetic device count (1, 2, or 20).",
    )
    parser.add_argument(
        "--output",
        type=Path,
        required=True,
        help="New output directory for synthetic rehearsal artifacts (must not exist).",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Print full synthetic rehearsal report JSON to stdout.",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    try:
        args = parse_args(argv)
    except SystemExit as exc:
        return int(exc.code) if isinstance(exc.code, int) else 2

    try:
        report = run_rehearsal(args.devices, args.output)
    except FileExistsError as exc:
        print(f"ERROR [SYNTHETIC REHEARSAL]: {exc}", file=sys.stderr)
        return 1
    except Exception as exc:
        print(f"ERROR [SYNTHETIC REHEARSAL]: {exc}", file=sys.stderr)
        return 1

    if args.json:
        print(json.dumps(report, indent=2, ensure_ascii=False))
    else:
        print("=" * 76)
        print(SYNTHETIC_BANNER)
        print("=" * 76)
        print(f"Status:            {report['status'].upper()} (synthetic=true, logic_only)")
        print(f"Synthetic devices: {report['devices_count']} (tracked: {report['tracked_synthetic_device']})")
        print(f"Virtual duration:  {report['virtual_clock']['virtual_duration_hours']:.1f}h")
        print(f"Runs reconciled:   {report['reconciliation']['runs_in_jsonl']} JSONL == {report['reconciliation']['runs_in_sqlite']} SQLite")
        print(f"Disconnect cycles: {report['soak_report']['cycles']['full_cycles']}")
        print(f"Output directory:  {report['artifacts']['output_dir']}")
        print("=" * 76)

    return 0 if report["status"] == "pass" else 1


if __name__ == "__main__":
    sys.exit(main())
