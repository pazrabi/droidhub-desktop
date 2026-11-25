"""Classify a local ADB inventory for the USB setup wizard."""

from __future__ import annotations

from collections import Counter
from collections.abc import Mapping, Sequence

from desktop.adb_client import is_network_serial
from desktop.device_links import DeviceLinkValidationError, validate_identifier

_COUNTS = ("ready", "unauthorized", "offline", "ambiguous", "unverified", "other")
USB_SETUP_STATUSES = frozenset({
    "adb_missing", "checking", "adb_error", "empty", "unauthorized", "offline",
    "ambiguous", "unverified", "unavailable", "ready", "ready_with_issues",
})


def assess_usb_setup(*, adb_available: bool, inventory_state: str, devices: Sequence) -> dict:
    """Count fresh USB candidates, with ready phones taking precedence in a mixed park."""
    if inventory_state not in {"pending", "ok", "error"}:
        raise ValueError("Invalid ADB inventory state")
    counts = dict.fromkeys(_COUNTS, 0)
    status = "adb_missing"
    if adb_available and inventory_state != "ok":
        status = "checking" if inventory_state == "pending" else "adb_error"
    elif adb_available:
        rows = [device if isinstance(device, Mapping) else vars(device) for device in devices]
        serial_counts = Counter(row["serial"] for row in rows if isinstance(row.get("serial"), str))
        for row in rows:
            serial = row.get("serial")
            if row.get("is_network") or is_network_serial(serial):
                continue
            if isinstance(serial, str) and serial.lower().startswith("emulator-"):
                continue
            try:
                validate_identifier(serial, name="serial")
            except DeviceLinkValidationError:
                counts["ambiguous"] += 1
                continue
            if serial_counts[serial] != 1:
                counts["ambiguous"] += 1
                continue
            state = (row.get("state") or "").strip().lower()
            usb_info = row.get("usb_info")
            if state in {"unauthorized", "offline"}:
                counts[state] += 1
            elif state == "device" and not (isinstance(usb_info, str) and usb_info.strip()):
                counts["unverified"] += 1
            elif state == "device" and row.get("is_ready"):
                counts["ready"] += 1
            else:
                counts["other"] += 1
        total = sum(counts.values())
        if counts["ready"]:
            status = "ready" if counts["ready"] == total else "ready_with_issues"
        elif total:
            status = next((code for code in _COUNTS[1:-1] if counts[code]), "unavailable")
        else:
            status = "empty"

    return {"status": status, **{f"{key}_count": value for key, value in counts.items()}}
