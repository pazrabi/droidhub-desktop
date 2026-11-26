"""Проверка, что указанный пакет доступен в основном профиле Android."""

from __future__ import annotations

from typing import Callable

from desktop.readiness_scenario import PROBE_FAILED, ProbeError, STEP_TRANSPORT, USB_SESSION_CHANGED
from desktop.readiness_usb_probe import USBReadinessProbe

STEP_INSTALLED_APP = "installed_app"
APP_NOT_INSTALLED = "APP_NOT_INSTALLED"


def run_package_check(
    probe: USBReadinessProbe, device_id: str, *, package: str,
    cancelled: Callable[[], bool], on_step: Callable[[dict], None] | None = None,
) -> dict:
    steps = []
    result = {"device_id": device_id, "route": "usb", "steps": steps, "safe_retry": True}

    def evaluate(step: str, check: Callable[[], object]) -> object:
        try:
            value = check()
            code = APP_NOT_INSTALLED if value is False else None
        except ProbeError as exc:
            value, code = None, exc.code
        entry = {"id": step, "status": "failed" if code else "succeeded"}
        if code:
            entry["code"] = code
        steps.append(entry)
        if on_step is not None:
            on_step(entry)
        result.update(step=step, status=entry["status"], code=code, safe_retry=code != USB_SESSION_CHANGED)
        if code is None:
            result["last_ok_step"] = step
        return value

    def transport_id() -> str:
        transport = probe.check_transport(device_id, timeout=3).transport_id
        if not transport:
            raise ProbeError(PROBE_FAILED)
        return transport

    if cancelled():
        return {**result, "status": "cancelled"}
    transport = evaluate(STEP_TRANSPORT, transport_id)
    if transport is None:
        return result
    if cancelled():
        return {**result, "status": "cancelled", "step": STEP_INSTALLED_APP}
    evaluate(STEP_INSTALLED_APP, lambda: probe.package_installed(
        device_id, package=package, timeout=5, expected_transport_id=transport,
    ))
    return result
