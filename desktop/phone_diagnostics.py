"""Диагностика телефона через подтверждённый USB-транспорт без изменения настроек."""

from __future__ import annotations

import re
from typing import Callable

from desktop.readiness_scenario import (
    ADB_UNAUTHORIZED, BATTERY_LOW, INVALID_FRAME, PROBE_FAILED, STATUS_CANCELLED, STATUS_FAILED,
    STATUS_SUCCEEDED, STEP_ANDROID_VERSION, STEP_BATTERY, STEP_CHECK_THRESHOLD, STEP_FRAME, STEP_TRANSPORT,
    TIMEOUT, TIMEOUT_ANDROID_VERSION, TIMEOUT_BATTERY, TIMEOUT_FRAME, TIMEOUT_TRANSPORT,
    USB_DISCONNECTED, USB_SESSION_CHANGED, ProbeError,
)
from desktop.readiness_usb_probe import USBReadinessProbe

STATUS_SKIPPED = "skipped"
STEP_BOOT = "boot"
STEP_STORAGE = "storage"
STEP_MEMORY = "memory"
STEP_NETWORK = "network"
STEP_HARDWARE = "hardware"
BOOT_INCOMPLETE = "BOOT_INCOMPLETE"
BATTERY_UNHEALTHY = "BATTERY_UNHEALTHY"
NO_DEFAULT_NETWORK = "NO_DEFAULT_NETWORK"

_TRANSPORT_ERRORS = {USB_DISCONNECTED, USB_SESSION_CHANGED, ADB_UNAUTHORIZED}
_ERROR_CODES = _TRANSPORT_ERRORS | {
    TIMEOUT, PROBE_FAILED, INVALID_FRAME, BOOT_INCOMPLETE, BATTERY_UNHEALTHY, NO_DEFAULT_NETWORK,
}

_BATTERY_HEALTH = {
    "good": "в норме", "unknown": "состояние неизвестно", "overheat": "перегрев",
    "dead": "неисправна", "over_voltage": "повышенное напряжение", "failure": "сбой", "cold": "переохлаждение",
}
_NETWORK_TRANSPORT = {
    "NONE": "нет активной сети", "WIFI": "Wi-Fi", "CELLULAR": "мобильная сеть",
    "ETHERNET": "Ethernet", "VPN": "VPN", "BLUETOOTH": "Bluetooth",
}
_INTERNET_STATUS = {
    "validated": "интернет подтверждён Android",
    "not_validated": "Android не подтвердил интернет",
    "captive_portal": "сеть требует входа через веб-страницу",
}
_FEATURE_NAMES = {
    "camera": "камера", "microphone": "микрофон", "speakers": "аудиовыход",
    "wifi": "Wi-Fi", "bluetooth": "Bluetooth", "touchscreen": "сенсор",
}


def _format_check(step: str, value) -> tuple[dict, str | None]:
    """Сохранить только измерения и безопасную сводку для оператора."""
    if step == STEP_ANDROID_VERSION:
        if not re.fullmatch(r"[0-9]{1,3}(?:\.[0-9]{1,3}){0,3}", value):
            raise ProbeError(PROBE_FAILED)
        return {"version": value, "summary": f"Android {value}"}, None
    if step == STEP_BOOT:
        completed = value["completed"]
        return {"completed": completed}, None if completed else BOOT_INCOMPLETE
    if step == STEP_BATTERY:
        level, health, temperature, charging = (
            value["level"], value["health"], value["temperature_c"], value["charging"],
        )
        readings = [f"{level}%"]
        if health is not None:
            readings.append(_BATTERY_HEALTH[health])
        if temperature is not None:
            readings.append(f"{temperature:.1f} °C")
        if charging is not None:
            readings.append("идёт зарядка" if charging else "зарядка не идёт")
        code = BATTERY_UNHEALTHY if health not in (None, "unknown", "good") else None
        return {**value, "summary": " · ".join(readings)}, code
    if step in (STEP_STORAGE, STEP_MEMORY):
        free = value["free_bytes"] if step == STEP_STORAGE else value["available_bytes"]
        total = value["total_bytes"]
        return {**value, "summary": f"Доступно {free / 1024**3:.1f} из {total / 1024**3:.1f} ГиБ"}, None
    if step == STEP_NETWORK:
        transport = value["transport"]
        if transport is None:
            return {}, None
        readings = [_NETWORK_TRANSPORT.get(transport, transport)]
        internet = value["internet_status"]
        if internet in _INTERNET_STATUS:
            readings.append(_INTERNET_STATUS[internet])
        if value["dns_count"] is not None:
            readings.append(f"DNS-серверов: {value['dns_count']}")
        for key, label in (("vpn", "VPN"), ("proxy", "прокси"), ("private_dns", "частный DNS")):
            if value[key] is not None:
                readings.append(f"{label} {'вкл.' if value[key] else 'выкл.'}")
        code = NO_DEFAULT_NETWORK if transport == "NONE" else None
        return {**value, "summary": " · ".join(readings)}, code
    if step == STEP_FRAME:
        width, height = value
        return {"width": width, "height": height, "summary": f"{width} × {height} PNG"}, None
    declared = value["declared"]
    features = ", ".join(label for name, label in _FEATURE_NAMES.items() if declared[name])
    return {
        "declared": declared,
        "manual_checks": dict.fromkeys(("camera", "microphone", "speakers", "touchscreen"), "not_tested"),
        "summary": f"Android сообщает о наличии: {features}" if features else "Список возможностей пуст",
    }, None


def run_phone_diagnostics(
    probe: USBReadinessProbe,
    device_id: str,
    *,
    min_battery: int | None = None,
    cancelled: Callable[[], bool] | None = None,
    on_step: Callable[[dict], None] | None = None,
    control_check: Callable[..., dict] | None = None,
) -> dict:
    if probe is None:
        raise TypeError("probe must be provided")
    if not isinstance(device_id, str) or not device_id.strip():
        raise ValueError("device_id must be a non-empty string")

    if min_battery is not None and (type(min_battery) is not int or not 0 <= min_battery <= 100):
        raise ValueError("min_battery must be an integer between 0 and 100")

    steps = []
    last_ok_step = None
    battery = None
    first_failure = None

    def record_step(step: dict) -> None:
        steps.append(step)
        if on_step is not None:
            on_step(step)

    def result(status: str, step: str, code: str | None = None, *, safe_retry: bool = True) -> dict:
        return {
            "device_id": device_id, "status": status, "step": step, "code": code,
            "last_ok_step": last_ok_step, "safe_retry": safe_retry and code != USB_SESSION_CHANGED, "route": "usb",
            "steps": steps, "battery": battery,
        }

    if cancelled and cancelled():
        return result(STATUS_CANCELLED, STEP_TRANSPORT)
    try:
        transport_id = probe.check_transport(device_id, timeout=TIMEOUT_TRANSPORT).transport_id
        if not transport_id:
            raise ProbeError(PROBE_FAILED)
    except ProbeError as exc:
        code = exc.code if exc.code in _ERROR_CODES else PROBE_FAILED
        if cancelled and cancelled():
            return result(STATUS_CANCELLED, STEP_TRANSPORT)
        record_step({"id": STEP_TRANSPORT, "status": STATUS_FAILED, "code": code})
        return result(STATUS_FAILED, STEP_TRANSPORT, code)

    record_step({"id": STEP_TRANSPORT, "status": STATUS_SUCCEEDED})
    last_ok_step = STEP_TRANSPORT
    checks = (
        (STEP_ANDROID_VERSION, probe.android_version, TIMEOUT_ANDROID_VERSION),
        (STEP_BOOT, probe.boot_status, 3.0),
        (STEP_BATTERY, probe.battery_details, TIMEOUT_BATTERY),
        (STEP_STORAGE, probe.storage_info, 5.0),
        (STEP_MEMORY, probe.memory_info, 5.0),
        (STEP_NETWORK, probe.network_summary, 5.0),
        (STEP_FRAME, probe.frame_size, TIMEOUT_FRAME),
        (STEP_HARDWARE, probe.hardware_features, 5.0),
    )
    optional = {STEP_NETWORK, STEP_HARDWARE}

    for step, check, timeout in checks:
        if cancelled and cancelled():
            return result(STATUS_CANCELLED, step)
        try:
            value = check(device_id, timeout=timeout, expected_transport_id=transport_id)
            fields, code = _format_check(step, value)
        except ProbeError as exc:
            fields = {}
            code = exc.code if exc.code in _ERROR_CODES else PROBE_FAILED

        if cancelled and cancelled():
            return result(STATUS_CANCELLED, step)
        if step == STEP_BATTERY:
            battery = fields.get("level")
        if step in optional and (code == PROBE_FAILED or (not fields and code is None)):
            record_step({"id": step, "status": STATUS_SKIPPED})
        elif code is not None:
            record_step({"id": step, "status": STATUS_FAILED, "code": code, **fields})
            if first_failure is None or code == USB_SESSION_CHANGED:
                first_failure = (step, code)
            if code in _TRANSPORT_ERRORS:
                if control_check is not None:
                    record_step({"id": "control", "status": STATUS_SKIPPED, "code": code})
                break
        else:
            record_step({"id": step, "status": STATUS_SUCCEEDED, **fields})
            last_ok_step = step

        if step == STEP_BATTERY and min_battery is not None and battery is not None:
            if cancelled and cancelled():
                return result(STATUS_CANCELLED, STEP_CHECK_THRESHOLD)
            threshold_failed = battery < min_battery
            threshold = {
                "id": STEP_CHECK_THRESHOLD,
                "status": STATUS_FAILED if threshold_failed else STATUS_SUCCEEDED,
                "summary": f"Заряд {battery}%, минимум {min_battery}%",
            }
            if threshold_failed:
                threshold["code"] = BATTERY_LOW
                if first_failure is None:
                    first_failure = (STEP_CHECK_THRESHOLD, BATTERY_LOW)
            else:
                last_ok_step = STEP_CHECK_THRESHOLD
            record_step(threshold)

    else:
        if control_check is not None:
            if cancelled and cancelled():
                return result(STATUS_CANCELLED, "control")
            control = control_check(
                cancelled=cancelled or (lambda: False), on_step=record_step, expected_transport_id=transport_id,
            )
            state, step, code = control["status"], control.get("step", "control"), control.get("code")
            if state == STATUS_SUCCEEDED:
                last_ok_step = step
            else:
                if state == STATUS_FAILED and not control.get("steps"):
                    record_step({"id": step, "status": STATUS_FAILED, "code": code})
                if state == STATUS_CANCELLED or first_failure is None or not control["safe_retry"]:
                    return result(state, step, code, safe_retry=control["safe_retry"])

    if first_failure is not None:
        return result(STATUS_FAILED, *first_failure)
    return result(STATUS_SUCCEEDED, last_ok_step)
