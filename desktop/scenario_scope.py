"""Validate the USB sessions confirmed for a scenario's exact set of targets."""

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
