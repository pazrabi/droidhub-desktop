"""Open Android Settings on an authorized USB phone and verify the focused window."""

from collections.abc import Callable

from desktop.input_journal import InputJournal
from desktop.readiness_scenario import PROBE_FAILED, ProbeError, STEP_TRANSPORT, USB_SESSION_CHANGED
from desktop.readiness_usb_probe import USBReadinessProbe


def run_settings_check(
    probe: USBReadinessProbe, device_id: str, *,
    cancelled: Callable[[], bool], on_step: Callable[[dict], None] | None = None,
    must_reconcile: bool = False, journal: InputJournal | None = None,
    expected_transport_id: str | None = None,
) -> dict:
    steps = []

    def step(step_id: str, status: str, code: str | None = None) -> None:
        entry = {"id": step_id, "status": status}
        if code is not None:
            entry["code"] = code
        steps.append(entry)
        if on_step is not None:
            on_step(entry)

    def report(step_id: str, status: str, code: str | None = None, *, safe_retry: bool = True) -> dict:
        return {"device_id": device_id, "status": status, "step": step_id, "steps": steps,
                "code": code, "route": "usb", "safe_retry": safe_retry}

    transport_step = STEP_TRANSPORT if expected_transport_id is None else "control"
    if cancelled():
        return report(transport_step, "cancelled")
    try:
        transport = probe.check_transport(device_id, timeout=3.0).transport_id
        if not transport:
            raise ProbeError(PROBE_FAILED)
        if expected_transport_id is not None and transport != expected_transport_id:
            raise ProbeError(USB_SESSION_CHANGED)
    except ProbeError as exc:
        step(transport_step, "failed", exc.code)
        return report(transport_step, "failed", exc.code, safe_retry=exc.code != USB_SESSION_CHANGED)
    if expected_transport_id is None:
        step(STEP_TRANSPORT, "succeeded")

    pending = journal.pending(device_id) if journal is not None else None
    if must_reconcile or pending is not None:
        if cancelled():
            return report("settings_reconciled", "cancelled", safe_retry=False)
        try:
            visible = probe.android_settings_visible(device_id, timeout=4.0, expected_transport_id=transport)
        except ProbeError:
            visible = False
        if not visible:
            step("settings_reconciled", "failed", "INPUT_OUTCOME_UNKNOWN")
            return report("settings_reconciled", "failed", "INPUT_OUTCOME_UNKNOWN", safe_retry=False)
        if pending is not None:
            journal.finish(device_id, pending, "reconciled")
        step("settings_reconciled", "succeeded", "SETTINGS_VISIBLE")
        return report("settings_reconciled", "succeeded")

    if cancelled():
        step("settings_open", "skipped", "INPUT_NOT_SENT")
        return report("settings_open", "cancelled", "INPUT_NOT_SENT")
    try:
        display_awake = probe.android_display_awake(device_id, timeout=3.0, expected_transport_id=transport)
    except ProbeError as exc:
        step("settings_screen", "failed", exc.code)
        return report("settings_screen", "failed", exc.code, safe_retry=exc.code != USB_SESSION_CHANGED)
    if not display_awake:
        step("settings_screen", "failed", "SCREEN_ASLEEP")
        return report("settings_screen", "failed", "SCREEN_ASLEEP")
    step("settings_screen", "succeeded")
    if cancelled():
        step("settings_open", "skipped", "INPUT_NOT_SENT")
        return report("settings_open", "cancelled", "INPUT_NOT_SENT")
    intent = journal.begin(device_id, "open_settings") if journal is not None else None
    step("settings_intent", "succeeded")
    try:
        probe.open_android_settings(device_id, timeout=5.0, expected_transport_id=transport)
        visible = probe.android_settings_visible(device_id, timeout=4.0, expected_transport_id=transport)
    except ProbeError:
        visible = False
    if not visible:
        step("settings_open", "failed", "INPUT_OUTCOME_UNKNOWN")
        return report("settings_open", "failed", "INPUT_OUTCOME_UNKNOWN", safe_retry=False)
    if intent is not None:
        journal.finish(device_id, intent, "confirmed")
    step("settings_open", "succeeded", "SETTINGS_VISIBLE")
    return report("settings_open", "succeeded")
