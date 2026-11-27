"""Validate the route, targets and exclusions confirmed for a scenario."""

from __future__ import annotations

import re
from collections.abc import Mapping, Sequence

_TRANSPORT_ID = re.compile(r"[1-9][0-9]*")


def is_transport_id(value: object) -> bool:
    return isinstance(value, str) and _TRANSPORT_ID.fullmatch(value) is not None


def validate_transport_ids(
    targets: Sequence[str], transport_ids: Mapping[str, str] | None,
) -> dict[str, str] | None:
    if transport_ids is None:
        return None
    if (
        set(transport_ids) != set(targets)
        or not all(is_transport_id(value) for value in transport_ids.values())
        or len(set(transport_ids.values())) != len(targets)
    ):
        raise ValueError("Укажите уникальный ADB transport_id для каждой цели.")
    return dict(transport_ids)


def validate_execution_plan(targets: Sequence[str], plan: dict | None) -> dict | None:
    if plan is None:
        return None
    if (
        not isinstance(plan, dict) or set(plan) - {"route", "excluded", "adb_server_instance"}
        or "excluded" not in plan or plan.get("route") != "usb"
    ):
        raise ValueError("План запуска должен использовать USB-маршрут.")
    if not isinstance(plan["excluded"], list):
        raise ValueError("Укажите список исключённых телефонов с причинами.")
    seen = set(targets)
    excluded = []
    for row in plan["excluded"]:
        if not isinstance(row, dict) or set(row) != {"device_id", "reason"}:
            raise ValueError("Укажите идентификатор и причину исключения телефона.")
        device_id, reason = row["device_id"], row["reason"]
        if not all(
            isinstance(value, str) and value and value == value.strip() and value.isprintable()
            for value in (device_id, reason)
        ):
            raise ValueError("Укажите непустые идентификатор и причину исключения телефона.")
        if device_id in seen:
            raise ValueError("Идентификаторы целей и исключённых телефонов должны быть уникальны.")
        seen.add(device_id)
        excluded.append({"device_id": device_id, "reason": reason})
    snapshot = {"route": "usb", "excluded": excluded}
    if "adb_server_instance" in plan:
        instance = plan["adb_server_instance"]
        if not isinstance(instance, str) or not re.fullmatch(r"[0-9a-f]{64}", instance):
            raise ValueError("Некорректный идентификатор экземпляра сервера ADB.")
        snapshot["adb_server_instance"] = instance
    return snapshot
