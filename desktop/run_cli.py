"""Планирование и запуск USB-сценариев, чтение отчётов из терминала."""

from __future__ import annotations

import argparse
import json
import sys

from desktop.readiness_scenario import PHONE_DIAGNOSTICS, READINESS, USB_DIAGNOSTICS
from desktop.scenario_registry import SCENARIOS
from desktop.scenario_scope import validate_execution_plan, validate_transport_ids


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
    commands.add_parser("scenarios", parents=[common], help="List scenarios and supported parameters")
    history = commands.add_parser("history", parents=[common], help="List recent runs")
    history.add_argument("--limit", type=int, default=50, help="Number of runs (1–100)")
    status = commands.add_parser("status", parents=[common], help="Show a saved report")
    status.add_argument("run_id", metavar="RUN_ID")
    events = commands.add_parser("events", parents=[common], help="Read recorded progress")
    events.add_argument("run_id", metavar="RUN_ID")
    events.add_argument("--after", type=int, default=0, metavar="CURSOR")
    events.add_argument("--limit", type=int, default=100)
    input_status = commands.add_parser("input-status", parents=[common], help="Show the pending input operation")
    input_status.add_argument("--device", required=True, metavar="SERIAL")
    input_reconcile = commands.add_parser("input-reconcile", help="Record a manually verified USB input outcome")
    input_reconcile.add_argument("--device", required=True, metavar="SERIAL")
    input_reconcile.add_argument("--confirm", required=True, metavar="SERIAL",
                                 help="Repeat the serial after checking the actual state on the phone")
    input_reconcile.add_argument("--intent", required=True, metavar="ID")
    plan = commands.add_parser("plan", parents=[common], help="Show exact targets and parameters without running")
    cancel = commands.add_parser("cancel", parents=[common], help="Request cancellation of a running USB scenario")
    cancel.add_argument("run_id", metavar="RUN_ID")
    start = commands.add_parser("start", parents=[common], help="Start a USB scenario and return its run ID")
    plan.add_argument("--snapshot-usb", action="store_true", help="Read the current USB transport ID for each target")
    check = commands.add_parser(
        "check", parents=[common], help="Check specified USB phones", epilog=parser.epilog,
    )
    for command in (plan, start, check):
        command.add_argument("--device", action="append", required=True, metavar="SERIAL", help="Target serial, repeatable")
        command.add_argument("--scenario", choices=SCENARIOS, default=READINESS)
        parameters = {name: field for definition in SCENARIOS.values() for name, field in definition.parameters.items()}
        for name, field in parameters.items():
            flag = "--" + name.replace("_", "-")
            if type(field.default) is bool:
                command.add_argument(flag, action="store_true", default=None)
            else:
                command.add_argument(flag, type=type(field.default))
    for command in (start, check):
        command.add_argument("--transport", action="append", metavar="SERIAL=ID",
                             help="Require the confirmed USB session for each target, repeatable")
        command.add_argument("--adb-server-instance", metavar="ID",
                             help="Require the local ADB server instance from the USB plan")
        command.add_argument("--request-id", help="Reuse the same identifier when repeating a start request")
        command.add_argument(
            "--confirm", nargs="+", required=True, metavar="SERIAL",
            help="Repeat the exact target serials to confirm the check",
        )
    return parser


def _capture_usb_scope(serials: list[str]) -> tuple[dict, str | None]:
    from desktop.adb_server_instance import local_adb_server_instance
    from desktop.binaries import find_adb
    from desktop.readiness_usb_probe import USBReadinessProbe

    adb = find_adb()
    if not adb.found or not adb.path:
        raise RuntimeError(adb.error or "ADB не найден.")
    before = local_adb_server_instance()
    probe = USBReadinessProbe(adb.path)
    bindings = probe.capture_transport_ids(serials, timeout=3)
    after = local_adb_server_instance()
    if before != after:
        if after is None:
            raise ValueError("Сервер ADB изменился во время подтверждения USB-плана.")
        # adb devices may start ADB; resnapshot once against the running instance.
        bindings = USBReadinessProbe(adb.path, adb_server_instance=after).capture_transport_ids(serials, timeout=3)
    return bindings, after


def _error(message: str, code: int) -> int:
    print(f"error: {message}", file=sys.stderr)
    return code


def _display_report(report: dict) -> None:
    scenario = f"  {report['scenario']}" if report.get("scenario") else ""
    print(f"{report['run_id']}{scenario}  {report['status']}")
    plan = report.get("execution_plan")
    if plan is not None:
        print(f"  route={plan['route']}")
        for row in plan["excluded"]:
            print(f"  {row['device_id']}  excluded  {row['reason']}")
    for target in report.get("targets", []):
        result = target.get("result") or {}
        detail = f"  {result['code']}" if result.get("code") else ""
        if result.get("battery") is not None:
            detail += f"  battery={result['battery']}%"
        if result.get("last_ok_step"):
            detail += f"  last_ok_step={result['last_ok_step']}"
        print(f"  {target.get('device_id', '?')}  {target['status']}{detail}")


def _handle_input_journal(args) -> int:
    from desktop.binaries import find_adb
    from desktop.device_input import claim_device_input, device_input_journal
    from desktop.input_journal import InputJournalError
    from desktop.readiness_scenario import ProbeError
    from desktop.readiness_usb_probe import USBReadinessProbe

    if not args.device or args.device != args.device.strip():
        return _error("invalid device serial", 1)
    if args.command == "input-reconcile" and args.confirm != args.device:
        return _error("--confirm must match --device", 1)
    try:
        journal = device_input_journal()
        pending = journal.pending(args.device)
        if args.command == "input-status":
            info = None if pending is None else {"id": pending.id, "action": pending.action, "status": "unknown"}
            if getattr(args, "json", False):
                print(json.dumps({"pending": info}))
            else:
                print("Нет команд для сверки." if info is None else f"{pending.id}  {pending.action}  unknown")
            return 0
        if pending is None or pending.id != args.intent:
            return _error("Укажите ID текущей команды из input-status.", 2)
        if pending.action in {"open_settings", "http_proxy"}:
            return _error("Для этой команды используйте штатную сверку в приложении.", 1)
        with claim_device_input(args.device, reconcile_action=pending.action) as owner:
            if owner.pending(args.device) != pending:
                return _error("Запись о команде USB уже изменилась.", 2)
            bindings, generation = _capture_usb_scope([args.device])
            adb = find_adb()
            if generation is None or not adb.found or not adb.path:
                return _error("Не удалось подтвердить экземпляр ADB.", 3)
            probe = USBReadinessProbe(adb.path, transport_ids=bindings, adb_server_instance=generation)
            probe.check_usb_identity(args.device, timeout=3.0)
            owner.finish(args.device, pending, "reconciled")
        print("Сверка записана. Команда не повторялась.")
        return 0
    except (InputJournalError, OSError, ProbeError, ValueError, RuntimeError) as exc:
        return _error(str(exc), 3)


def main(
    argv: list[str] | None = None, *, db_path_fn=None, list_runs_fn=None,
    get_run_fn=None, run_check_fn=None, run_diagnostics_fn=None, run_full_diagnostics_fn=None,
) -> int:
    args = _parser().parse_args(argv)
    if args.command in {"input-status", "input-reconcile"}:
        return _handle_input_journal(args)
    if args.command == "scenarios":
        definitions = [definition.describe() for definition in SCENARIOS.values()]
        if getattr(args, "json", False):
            print(json.dumps({"schema_version": 1, "scenarios": definitions}, ensure_ascii=False))
        else:
            for definition in SCENARIOS.values():
                print(f"{definition.id}@{definition.version}  {definition.title}")
        return 0
    if args.command in {"history", "events"} and not 1 <= args.limit <= 100:
        return _error("--limit must be between 1 and 100", 1)
    if args.command == "events" and not 0 <= args.after < 2**63:
        return _error("--after must be a non-negative SQLite cursor", 1)
    transport_ids = None
    execution_plan = None
    if args.command in {"plan", "start", "check"}:
        if any(not serial or serial != serial.strip() for serial in args.device):
            return _error("invalid device serial", 1)
        if len(args.device) != len(set(args.device)):
            return _error("duplicate device serials are not allowed", 1)
        definition = SCENARIOS[args.scenario]
        names = {name for scenario in SCENARIOS.values() for name in scenario.parameters}
        supplied = {name: getattr(args, name) for name in names if getattr(args, name) is not None}
        try:
            definition.validate_targets(args.device)
            params = definition.normalize(supplied)
        except ValueError as exc:
            return _error(str(exc), 1)
        if args.command != "plan" and args.request_id is not None and (
            not args.request_id.strip() or len(args.request_id) > 128
        ):
            return _error("--request-id must contain between 1 and 128 characters", 1)
        if args.command != "plan" and sorted(args.confirm) != sorted(args.device):
            return _error("--confirm must contain exactly the target serials", 1)
        if args.command != "plan" and args.transport is not None:
            pairs = [option.rpartition("=") for option in args.transport]
            if any(not separator for _, separator, _ in pairs) or len(pairs) != len(args.device):
                return _error("--transport requires one SERIAL=ID per target", 1)
            try:
                transport_ids = validate_transport_ids(args.device, {serial: value for serial, _, value in pairs})
            except ValueError as exc:
                return _error(str(exc), 1)
        if args.command != "plan" and args.adb_server_instance is not None:
            if transport_ids is None:
                return _error("--adb-server-instance requires --transport for all targets", 1)
            try:
                execution_plan = validate_execution_plan(args.device, {
                    "route": "usb", "excluded": [], "adb_server_instance": args.adb_server_instance,
                })
            except ValueError as exc:
                return _error(str(exc), 1)
        if args.command == "plan":
            if args.snapshot_usb:
                try:
                    transport_ids, instance = _capture_usb_scope(args.device)
                    execution_plan = {"route": "usb", "excluded": []}
                    if instance is not None:
                        execution_plan["adb_server_instance"] = instance
                except Exception as exc:
                    return _error(str(exc), 3)
            if getattr(args, "json", False):
                print(json.dumps({
                    "schema_version": 1, "scenario": args.scenario, "scenario_version": definition.version,
                    "params": params, "targets": args.device,
                    **({
                        "transport_ids": transport_ids, "execution_plan": execution_plan,
                    } if transport_ids is not None else {}),
                }, ensure_ascii=False))
            else:
                print(f"{args.scenario}  {', '.join(args.device)}  {json.dumps(params)}")
                if transport_ids is not None:
                    print("route=usb", *(f"{serial}={value}" for serial, value in transport_ids.items()), sep="  ")
                    if instance is not None:
                        print(f"adb_server_instance={instance}")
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
                from desktop.scenario_worker import read_run as get_run_fn
            payload = get_run_fn(path, args.run_id)
            if payload is None:
                return _error(f"run not found: {args.run_id}", 2)
        elif args.command == "events":
            from desktop.run_history import get_run_events

            payload = get_run_events(path, args.run_id, after=args.after, limit=args.limit)
            if payload is None:
                return _error(f"run not found: {args.run_id}", 2)
        elif args.command == "cancel":
            from desktop.scenario_worker import cancel_run

            accepted = cancel_run(path, args.run_id)
            if accepted is None:
                return _error(f"run not found: {args.run_id}", 2)
            payload = {"run_id": args.run_id, "cancel_requested": accepted}
        else:
            overrides = {READINESS: run_check_fn, USB_DIAGNOSTICS: run_diagnostics_fn,
                         PHONE_DIAGNOSTICS: run_full_diagnostics_fn}
            custom_run = overrides.get(args.scenario)
            print(f"Running {args.scenario} on {len(args.device)} device(s)", file=sys.stderr)
            if custom_run is not None and args.command == "check" and execution_plan is None:
                payload = custom_run(path, args.device, **params)
            else:
                from desktop.scenario_worker import cancel_run, start_run, wait_for_run

                scope = {"transport_ids": transport_ids} if transport_ids is not None else {}
                if execution_plan is not None:
                    scope["execution_plan"] = execution_plan
                run_id = start_run(
                    path, args.device, scenario=args.scenario, request_id=args.request_id, **scope, **params,
                )
                if args.command == "start":
                    payload = {"run_id": run_id}
                else:
                    try:
                        payload = wait_for_run(path, run_id)
                    except KeyboardInterrupt:
                        cancel_run(path, run_id)
                        raise
    except KeyboardInterrupt:
        return _error("interrupted", 130)
    except Exception as exc:
        return _error(str(exc), 3)

    if getattr(args, "json", False):
        print(json.dumps({"schema_version": 1, **payload}, ensure_ascii=False))
    elif args.command == "start":
        print(payload["run_id"])
    elif args.command == "cancel":
        outcome = "cancel requested" if payload["cancel_requested"] else "already finished"
        print(f"{payload['run_id']}  {outcome}")
    elif args.command == "history":
        runs = payload["runs"]
        for run in runs:
            print(f"{run['run_id']}  {run['status']}  {run.get('created_at', '')}  {run.get('scenario', '')}")
        if not runs:
            print("No runs found.")
    elif args.command == "events":
        for event in payload["events"]:
            fields = [str(event["cursor"]), event["device_id"], event["step_id"] or "target", event["status"]]
            if event["code"]:
                fields.append(event["code"])
            print("  ".join(fields))
    else:
        _display_report(payload)
    return 0


if __name__ == "__main__":
    sys.exit(main())
