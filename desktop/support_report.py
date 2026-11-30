"""Build an allowlisted support report and save it as a local ZIP archive."""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import tempfile
import zipfile
from collections.abc import Mapping

from desktop import phone_diagnostics, readiness_scenario as scenario
from desktop.package_check import APP_NOT_INSTALLED, STEP_INSTALLED_APP
from desktop.usb_setup_status import USB_SETUP_STATUSES

SCHEMA_VERSION = 1
_COUNT_KEYS = (
    "ready_count", "unauthorized_count", "offline_count", "ambiguous_count",
    "unverified_count", "other_count",
)
_TARGET_STATUSES = {"queued", "running", "succeeded", "failed", "cancelled"}
_RUN_STATUSES = _TARGET_STATUSES | {"partial"}
_STEP_STATUSES = {"succeeded", "failed", "skipped"}
_STEPS = {scenario.STEP_TRANSPORT, scenario.STEP_ANDROID_VERSION, scenario.STEP_BATTERY,
          scenario.STEP_CHECK_THRESHOLD, scenario.STEP_FRAME, phone_diagnostics.STEP_BOOT,
          phone_diagnostics.STEP_STORAGE, phone_diagnostics.STEP_MEMORY,
          phone_diagnostics.STEP_NETWORK, phone_diagnostics.STEP_HARDWARE, STEP_INSTALLED_APP}
_CODES = {scenario.USB_DISCONNECTED, scenario.USB_SESSION_CHANGED, scenario.ADB_UNAUTHORIZED, scenario.TIMEOUT,
          scenario.PROBE_FAILED, scenario.BATTERY_LOW, scenario.INVALID_FRAME, "RUN_INTERRUPTED",
          phone_diagnostics.BOOT_INCOMPLETE, phone_diagnostics.BATTERY_UNHEALTHY,
          phone_diagnostics.NO_DEFAULT_NETWORK, APP_NOT_INSTALLED}
_VERSION = re.compile(r"[0-9]{1,3}(?:\.[0-9]{1,3}){1,2}")


def _mapping(value, field: str) -> Mapping:
    if not isinstance(value, Mapping):
        raise ValueError(f"{field}: expected mapping")
    return value


def _enum(value, allowed, field: str):
    if not isinstance(value, str) or value not in allowed:
        raise ValueError(f"{field}: unsupported value")
    return value


def _number(value, maximum: int, field: str) -> int:
    if type(value) is not int or not 0 <= value <= maximum:
        raise ValueError(f"{field}: expected bounded integer")
    return value


def _result(raw) -> dict | None:
    if raw is None:
        return None
    result = _mapping(raw, "result")
    clean = {}
    for key, allowed in (("code", _CODES), ("step", _STEPS), ("last_ok_step", _STEPS)):
        value = result.get(key)
        clean[key] = _enum(value, allowed, key) if value is not None else None
    battery = result.get("battery")
    clean["battery"] = _number(battery, 100, "battery") if battery is not None else None
    safe_retry = result.get("safe_retry")
    if safe_retry is not None and type(safe_retry) is not bool:
        raise ValueError("safe_retry: expected boolean")
    clean["safe_retry"] = safe_retry
    if "steps" in result:
        steps = result["steps"]
        if not isinstance(steps, (tuple, list)) or len(steps) > len(_STEPS):
            raise ValueError("result.steps: expected a bounded list")
        clean_steps = []
        seen = set()
        for raw_step in steps:
            step = _mapping(raw_step, "result.steps item")
            identifier = _enum(step.get("id"), _STEPS, "result.steps.id")
            if identifier in seen:
                raise ValueError("result.steps: duplicate step")
            seen.add(identifier)
            status = _enum(step.get("status"), _STEP_STATUSES, "result.steps.status")
            clean_step = {"id": identifier, "status": status}
            if step.get("code") is not None:
                clean_step["code"] = _enum(step["code"], _CODES, "result.steps.code")
            clean_steps.append(clean_step)
        clean["steps"] = clean_steps
    return clean


def _scope_summary(run: Mapping, *, labelled: bool) -> dict | None:
    if labelled:
        if "scope" not in run:
            return None
        summary = _mapping(run["scope"], "run.scope")
        excluded_count = summary.get("excluded_count")
    else:
        plan = run.get("execution_plan")
        if plan is None:
            return None
        summary = _mapping(plan, "execution_plan")
        exclusions = summary.get("excluded")
        if not isinstance(exclusions, (tuple, list)):
            raise ValueError("execution_plan.excluded: expected a list")
        excluded_count = len(exclusions)
    return {
        "route": _enum(summary.get("route"), {"usb"}, "run.scope.route"),
        "excluded_count": _number(excluded_count, 10_000, "run.scope.excluded_count"),
    }


def _build(setup: Mapping, versions: Mapping, run: Mapping | None, *, labelled: bool) -> dict:
    setup = _mapping(setup, "setup")
    versions = _mapping(versions, "versions")
    clean_setup = {"status": _enum(setup.get("status"), USB_SETUP_STATUSES, "setup.status")}
    clean_setup.update({key: _number(setup.get(key, 0), 10_000, key) for key in _COUNT_KEYS})
    tools = {}
    for tool, version in versions.items():
        _enum(tool, {"desktop", "adb", "scrcpy"}, "versions")
        if not isinstance(version, str) or not _VERSION.fullmatch(version):
            raise ValueError("Invalid tool version")
        tools[tool] = version

    clean_run = None
    if run is not None:
        run = _mapping(run, "run")
        clean_run = {"status": _enum(run.get("status"), _RUN_STATUSES, "run.status"), "targets": []}
        targets = run.get("targets", [])
        if not isinstance(targets, (tuple, list)) or len(targets) > 10_000:
            raise ValueError("run.targets: expected a bounded list")
        for position, item in enumerate(targets, 1):
            target = _mapping(item, "target")
            label = f"Device {position}"
            if labelled and target.get("device_label") != label:
                raise ValueError("Invalid device label")
            clean_run["targets"].append({
                "device_label": label,
                "status": _enum(target.get("status"), _TARGET_STATUSES, "target.status"),
                "result": _result(target.get("result")),
            })
        scope = _scope_summary(run, labelled=labelled)
        if scope is not None:
            clean_run["scope"] = scope
    return {"schema_version": SCHEMA_VERSION, "setup": clean_setup, "versions": tools, "run": clean_run}


def build_support_report(*, setup: Mapping, versions: Mapping, run: Mapping | None = None) -> dict:
    return _build(setup, versions, run, labelled=False)


def write_support_archive(path: str | Path, report: Mapping) -> Path:
    report = _mapping(report, "report")
    if type(report.get("schema_version")) is not int or report["schema_version"] != SCHEMA_VERSION:
        raise ValueError("Unsupported schema_version")
    clean = _build(report.get("setup"), report.get("versions"), report.get("run"), labelled=True)
    dest = Path(path)
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=dest.parent, suffix=".zip.tmp", delete=False) as tmp:
        staging = Path(tmp.name)
    try:
        with zipfile.ZipFile(staging, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("diagnostics.json", json.dumps(clean, indent=2, ensure_ascii=False))
        os.replace(staging, dest)
    finally:
        staging.unlink(missing_ok=True)
    return dest
