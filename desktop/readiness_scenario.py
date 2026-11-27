"""Проверка готовности и диагностика одной точной USB-цели."""

from __future__ import annotations

import re
from typing import Any, Callable, Optional

READINESS = "readiness"
USB_DIAGNOSTICS = "usb_diagnostics"
PHONE_DIAGNOSTICS = "phone_diagnostics"
FULL_DIAGNOSTICS = "full_diagnostics"
USB_SCENARIOS = (READINESS, USB_DIAGNOSTICS, PHONE_DIAGNOSTICS, FULL_DIAGNOSTICS)

# Stable error codes
USB_DISCONNECTED: str = "USB_DISCONNECTED"
USB_SESSION_CHANGED: str = "USB_SESSION_CHANGED"
ADB_UNAUTHORIZED: str = "ADB_UNAUTHORIZED"
TIMEOUT: str = "TIMEOUT"
PROBE_FAILED: str = "PROBE_FAILED"
BATTERY_LOW: str = "BATTERY_LOW"
INVALID_FRAME = "INVALID_FRAME"

# Step identifiers
STEP_TRANSPORT: str = "transport"
STEP_ANDROID_VERSION: str = "android_version"
STEP_BATTERY: str = "battery"
STEP_CHECK_THRESHOLD: str = "check_threshold"
STEP_FRAME = "frame"

# Status values
STATUS_SUCCEEDED: str = "succeeded"
STATUS_FAILED: str = "failed"
STATUS_CANCELLED: str = "cancelled"

# Timeouts in seconds for probe operations
TIMEOUT_TRANSPORT: float = 3.0
TIMEOUT_ANDROID_VERSION: float = 5.0
TIMEOUT_BATTERY: float = 5.0
TIMEOUT_FRAME = 5.0
MAX_FRAME_PIXELS = 24_000_000

# Set of valid probe error codes
_VALID_PROBE_CODES = frozenset({
    USB_DISCONNECTED,
    USB_SESSION_CHANGED,
    ADB_UNAUTHORIZED,
    TIMEOUT,
    PROBE_FAILED,
    INVALID_FRAME,
})


class ProbeError(Exception):
    """Small typed probe exception carrying a stable code only."""

    USB_DISCONNECTED: str = USB_DISCONNECTED
    ADB_UNAUTHORIZED: str = ADB_UNAUTHORIZED
    TIMEOUT: str = TIMEOUT
    PROBE_FAILED: str = PROBE_FAILED

    def __init__(self, code: str) -> None:
        raw_code = getattr(code, "value", code)
        self.code: str = str(raw_code)
        super().__init__(self.code)

    def __str__(self) -> str:
        return self.code

    def __repr__(self) -> str:
        return f"ProbeError({self.code!r})"


def _never_cancelled() -> bool:
    return False


def _is_valid_battery(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and 0 <= value <= 100


def run_readiness(
    probe: Any,
    device_id: str,
    *,
    min_battery: int = 20,
    cancelled: Optional[Callable[[], bool]] = _never_cancelled,
    on_step: Callable[[dict], None] | None = None,
) -> dict[str, Any]:
    """Проверить USB-цель и сопоставить заряд с порогом готовности."""
    if not _is_valid_battery(min_battery):
        raise ValueError(f"min_battery must be an integer between 0 and 100, got {min_battery!r}")
    return _run_usb_checks(probe, device_id, min_battery, False, cancelled, on_step)


def run_usb_diagnostics(
    probe: Any,
    device_id: str,
    *,
    check_frame: bool = False,
    cancelled: Callable[[], bool] | None = None,
    on_step: Callable[[dict], None] | None = None,
) -> dict[str, Any]:
    """Прочитать метаданные USB-цели и при необходимости проверить кадр."""
    if type(check_frame) is not bool:
        raise ValueError("check_frame должен быть логическим значением.")
    return _run_usb_checks(probe, device_id, None, check_frame, cancelled, on_step)


def _run_usb_checks(
    probe: Any, device_id: str, min_battery: int | None, check_frame: bool,
    cancelled: Callable[[], bool] | None, on_step: Callable[[dict], None] | None,
) -> dict[str, Any]:
    if probe is None:
        raise TypeError("probe must be provided")

    if not isinstance(device_id, str) or not device_id.strip():
        raise ValueError(f"device_id must be a non-empty string, got {device_id!r}")

    is_cancelled: Callable[[], bool] = cancelled if cancelled is not None else _never_cancelled

    steps: list[dict[str, Any]] = []
    last_ok_step: Optional[str] = None
    battery_value: Optional[int] = None

    def record_step(step: dict, code: str | None = None) -> None:
        steps.append(step)
        if on_step is not None:
            on_step({**step, "code": code} if code is not None else step)

    def _make_result(
        status: str,
        step: str,
        code: Optional[str] = None,
    ) -> dict[str, Any]:
        return {
            "device_id": device_id,
            "status": status,
            "step": step,
            "code": code,
            "last_ok_step": last_ok_step,
            "safe_retry": code != USB_SESSION_CHANGED,
            "route": "usb",
            "steps": steps,
            "battery": battery_value,
        }

    def _extract_error_code(exc: Exception) -> str:
        if isinstance(exc, ProbeError) and exc.code in _VALID_PROBE_CODES:
            return exc.code
        return PROBE_FAILED

    def _probe_failure(step: str, exc: Exception) -> dict[str, Any]:
        if min_battery is None and is_cancelled():
            return _make_result(STATUS_CANCELLED, step)
        code = _extract_error_code(exc)
        record_step({"id": step, "status": STATUS_FAILED}, code)
        return _make_result(STATUS_FAILED, step, code)

    # Step 1: transport
    if is_cancelled():
        return _make_result(STATUS_CANCELLED, STEP_TRANSPORT, None)

    try:
        transport = probe.check_transport(device_id, timeout=TIMEOUT_TRANSPORT)
    except Exception as exc:
        return _probe_failure(STEP_TRANSPORT, exc)

    record_step({"id": STEP_TRANSPORT, "status": STATUS_SUCCEEDED})
    last_ok_step = STEP_TRANSPORT
    transport_id = getattr(transport, "transport_id", None)
    binding = {"expected_transport_id": transport_id} if transport_id is not None else {}

    # Step 2: android_version
    if is_cancelled():
        return _make_result(STATUS_CANCELLED, STEP_ANDROID_VERSION, None)

    try:
        ver = probe.android_version(device_id, timeout=TIMEOUT_ANDROID_VERSION, **binding)
        if not isinstance(ver, str) or not ver.strip():
            raise ProbeError(PROBE_FAILED)
        if min_battery is None and not re.fullmatch(r"[0-9]{1,3}(?:\.[0-9]{1,3}){0,3}", ver):
            raise ProbeError(PROBE_FAILED)
    except Exception as exc:
        return _probe_failure(STEP_ANDROID_VERSION, exc)

    version_str = str(ver)
    record_step({
        "id": STEP_ANDROID_VERSION,
        "status": STATUS_SUCCEEDED,
        "version": version_str,
        "value": version_str,
    })
    last_ok_step = STEP_ANDROID_VERSION

    # Step 3: battery
    if is_cancelled():
        return _make_result(STATUS_CANCELLED, STEP_BATTERY, None)

    try:
        raw_battery = probe.battery_level(device_id, timeout=TIMEOUT_BATTERY, **binding)
        if not _is_valid_battery(raw_battery):
            raise ProbeError(PROBE_FAILED)
    except Exception as exc:
        return _probe_failure(STEP_BATTERY, exc)

    battery_value = raw_battery
    record_step({
        "id": STEP_BATTERY,
        "status": STATUS_SUCCEEDED,
        "battery": battery_value,
        "level": battery_value,
        "value": battery_value,
    })
    last_ok_step = STEP_BATTERY

    if min_battery is None:
        if not check_frame:
            status = STATUS_CANCELLED if is_cancelled() else STATUS_SUCCEEDED
            return _make_result(status, STEP_BATTERY)
        if is_cancelled():
            return _make_result(STATUS_CANCELLED, STEP_FRAME)
        try:
            width, height = probe.frame_size(device_id, timeout=TIMEOUT_FRAME, **binding)
            if (type(width) is not int or type(height) is not int
                    or width <= 0 or height <= 0 or width * height > MAX_FRAME_PIXELS):
                raise ProbeError(INVALID_FRAME)
        except Exception as exc:
            return _probe_failure(STEP_FRAME, exc)
        if is_cancelled():
            return _make_result(STATUS_CANCELLED, STEP_FRAME)
        record_step({"id": STEP_FRAME, "status": STATUS_SUCCEEDED, "width": width, "height": height})
        last_ok_step = STEP_FRAME
        return _make_result(STATUS_SUCCEEDED, STEP_FRAME)

    # Step 4: check_threshold
    if is_cancelled():
        return _make_result(STATUS_CANCELLED, STEP_CHECK_THRESHOLD, None)

    if battery_value < min_battery:
        record_step({"id": STEP_CHECK_THRESHOLD, "status": STATUS_FAILED}, BATTERY_LOW)
        return _make_result(STATUS_FAILED, STEP_CHECK_THRESHOLD, BATTERY_LOW)

    record_step({"id": STEP_CHECK_THRESHOLD, "status": STATUS_SUCCEEDED})
    last_ok_step = STEP_CHECK_THRESHOLD
    return _make_result(STATUS_SUCCEEDED, STEP_CHECK_THRESHOLD, None)


__all__ = [
    "ProbeError",
    "run_readiness",
    "run_usb_diagnostics",
    "READINESS",
    "USB_DIAGNOSTICS",
    "PHONE_DIAGNOSTICS",
    "USB_SCENARIOS",
    "USB_DISCONNECTED",
    "ADB_UNAUTHORIZED",
    "TIMEOUT",
    "PROBE_FAILED",
    "BATTERY_LOW",
    "INVALID_FRAME",
    "STEP_TRANSPORT",
    "STEP_ANDROID_VERSION",
    "STEP_BATTERY",
    "STEP_CHECK_THRESHOLD",
    "STEP_FRAME",
    "STATUS_SUCCEEDED",
    "STATUS_FAILED",
    "STATUS_CANCELLED",
]
