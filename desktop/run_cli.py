"""Планирование и запуск USB-сценариев, чтение отчётов из терминала."""

from __future__ import annotations

import argparse
import json
import sys

from desktop.readiness_scenario import PHONE_DIAGNOSTICS, READINESS, USB_DIAGNOSTICS, USB_SCENARIOS


class _Parser(argparse.ArgumentParser):
    def error(self, message):
        self.print_usage(sys.stderr)
        self.exit(1, f"{self.prog}: error: {message}\n")


def _parser() -> argparse.ArgumentParser:
    common = argparse.ArgumentParser(add_help=False, argument_default=argparse.SUPPRESS)
    common.add_argument("--database", metavar="PATH", help="SQLite journal path")
    common.add_argument("--json", action="store_true", help="Write versioned JSON to stdout")
    parser = _Parser(
        prog="python -m desktop.run_cli", parents=[common],
        description="Plan or run a USB scenario, or read the saved journal.",
        epilog="Exit status: 0 report returned, 1 bad arguments, 2 run not found, 3 workflow error, 130 interrupted.",
    )
    commands = parser.add_subparsers(dest="command", required=True)
    history = commands.add_parser("history", parents=[common], help="List recent runs")
    history.add_argument("--limit", type=int, default=50, help="Number of runs (1–100)")
    status = commands.add_parser("status", parents=[common], help="Show a saved report")
    status.add_argument("run_id", metavar="RUN_ID")
    plan = commands.add_parser("plan", parents=[common], help="Show exact targets and parameters without running")
    check = commands.add_parser(
        "check", parents=[common], help="Check specified USB phones", epilog=parser.epilog,
    )
    for command in (plan, check):
        command.add_argument("--device", action="append", required=True, metavar="SERIAL", help="Target serial, repeatable")
        command.add_argument("--scenario", choices=USB_SCENARIOS, default=READINESS)
        command.add_argument("--min-battery", type=int, help="Readiness only. Minimum battery percentage (default: 20)")
        command.add_argument("--check-frame", action="store_true", help="USB diagnostics only. Decode one PNG frame")
    check.add_argument(
        "--confirm", nargs="+", required=True, metavar="SERIAL",
        help="Repeat the exact target serials to confirm the check",
    )
    return parser


def _error(message: str, code: int) -> int:
    print(f"error: {message}", file=sys.stderr)
    return code


def _display_report(report: dict) -> None:
    scenario = f"  {report['scenario']}" if report.get("scenario") else ""
    print(f"{report['run_id']}{scenario}  {report['status']}")
    for target in report.get("targets", []):
        result = target.get("result") or {}
        detail = f"  {result['code']}" if result.get("code") else ""
        if result.get("battery") is not None:
            detail += f"  battery={result['battery']}%"
        if result.get("last_ok_step"):
            detail += f"  last_ok_step={result['last_ok_step']}"
        print(f"  {target.get('device_id', '?')}  {target['status']}{detail}")


def main(
    argv: list[str] | None = None, *, db_path_fn=None, list_runs_fn=None,
    get_run_fn=None, run_check_fn=None, run_diagnostics_fn=None, run_full_diagnostics_fn=None,
) -> int:
    args = _parser().parse_args(argv)
    if args.command == "history" and not 1 <= args.limit <= 100:
        return _error("--limit must be between 1 and 100", 1)
    if args.command in {"plan", "check"}:
        if any(not serial or serial != serial.strip() for serial in args.device):
            return _error("invalid device serial", 1)
        if len(args.device) != len(set(args.device)):
            return _error("duplicate device serials are not allowed", 1)
        if args.scenario == READINESS:
            if args.check_frame:
                return _error("--check-frame requires --scenario usb_diagnostics", 1)
            min_battery = 20 if args.min_battery is None else args.min_battery
            if not 0 <= min_battery <= 100:
                return _error("--min-battery must be between 0 and 100", 1)
            params = {"min_battery": min_battery}
        elif args.scenario == USB_DIAGNOSTICS:
            if args.min_battery is not None:
                return _error("--min-battery applies to readiness only", 1)
            params = {"check_frame": args.check_frame}
        else:
            if args.min_battery is not None or args.check_frame:
                return _error("phone_diagnostics runs a fixed set of checks", 1)
            params = {}
        if args.command == "check" and sorted(args.confirm) != sorted(args.device):
            return _error("--confirm must contain exactly the target serials", 1)
        if args.command == "plan":
            if getattr(args, "json", False):
                print(json.dumps({
                    "schema_version": 1, "scenario": args.scenario, "params": params, "targets": args.device,
                }, ensure_ascii=False))
            else:
                print(f"{args.scenario}  {', '.join(args.device)}  {json.dumps(params)}")
            return 0

    try:
        path = getattr(args, "database", None)
        if path is None:
            if db_path_fn is not None:
                path = db_path_fn()
            else:
                from desktop.link_storage import get_default_storage_dir

                path = get_default_storage_dir() / "script-runs.sqlite3"

        if args.command == "history":
            if list_runs_fn is None:
                from desktop.run_history import list_runs as list_runs_fn
            payload = {"runs": list_runs_fn(path, limit=args.limit)}
        elif args.command == "status":
            if get_run_fn is None:
                from desktop.run_history import get_run as get_run_fn
            payload = get_run_fn(path, args.run_id)
            if payload is None:
                return _error(f"run not found: {args.run_id}", 2)
        elif args.scenario == READINESS:
            if run_check_fn is None:
                from desktop.readiness_runtime import run_check as run_check_fn
            print(f"Running readiness check on {len(args.device)} device(s)", file=sys.stderr)
            payload = run_check_fn(path, args.device, **params)
        elif args.scenario == USB_DIAGNOSTICS:
            if run_diagnostics_fn is None:
                from desktop.readiness_runtime import run_diagnostics as run_diagnostics_fn
            print(f"Running USB diagnostics on {len(args.device)} device(s)", file=sys.stderr)
            payload = run_diagnostics_fn(path, args.device, **params)
        elif args.scenario == PHONE_DIAGNOSTICS:
            if run_full_diagnostics_fn is None:
                from desktop.readiness_runtime import run_full_diagnostics as run_full_diagnostics_fn
            print(f"Running full diagnostics on {len(args.device)} device(s)", file=sys.stderr)
            payload = run_full_diagnostics_fn(path, args.device)
    except KeyboardInterrupt:
        return _error("interrupted", 130)
    except Exception as exc:
        return _error(str(exc), 3)

    if getattr(args, "json", False):
        print(json.dumps({"schema_version": 1, **payload}, ensure_ascii=False))
    elif args.command == "history":
        runs = payload["runs"]
        for run in runs:
            print(f"{run['run_id']}  {run['status']}  {run.get('created_at', '')}  {run.get('scenario', '')}")
        if not runs:
            print("No runs found.")
    else:
        _display_report(payload)
    return 0


if __name__ == "__main__":
    sys.exit(main())
