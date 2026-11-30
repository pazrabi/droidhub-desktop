"""Снимок устройства для таблицы Парка и фильтр состояния."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any


@dataclass
class DeviceRow:
    """Снимок состояния отдельного устройства в Парке."""

    device_id: str
    name: str | None = None
    model: str | None = None
    status: str = "Готов · USB"
    battery: int | None = None
    last_seen: str | None = None
    usb_info: str | None = None
    product: str | None = None
    device_code: str | None = None
    transport_id: str | None = None

    @property
    def serial(self) -> str:
        return self.device_id

    @property
    def state_display(self) -> str:
        return self.status or ""

    @property
    def state(self) -> str:
        if not self.is_ready:
            st = (self.status or "").lower()
            if "авториз" in st or "допуск" in st:
                return "unauthorized"
            if "связи" in st or "offline" in st:
                return "offline"
            return "unknown"
        return "device"

    @property
    def is_ready(self) -> bool:
        return (self.status or "").startswith("Готов") or "готов" in (self.status or "").lower()

    @property
    def is_network(self) -> bool:
        return False

    @property
    def connection_type(self) -> str:
        return "USB"

    @property
    def model_display(self) -> str:
        return self.model or self.device_id

    @classmethod
    def from_raw(cls, item: dict[str, Any] | DeviceRow) -> DeviceRow:
        """Создает DeviceRow из словаря или другого объекта с нужными полями."""
        if isinstance(item, cls):
            return item
        if hasattr(item, "__dataclass_fields__"):
            return cls(
                device_id=str(getattr(item, "device_id", getattr(item, "serial", ""))),
                name=getattr(item, "name", None),
                model=getattr(item, "model", None),
                status=str(getattr(item, "status", getattr(item, "state_display", "Готов · USB"))),
                battery=getattr(item, "battery", getattr(item, "battery_level", None)),
                last_seen=getattr(item, "last_seen", None),
                usb_info=getattr(item, "usb_info", None),
                product=getattr(item, "product", None),
                device_code=getattr(item, "device_code", None),
                transport_id=getattr(item, "transport_id", None),
            )
        if isinstance(item, dict):
            return cls(
                device_id=str(item["device_id"]),
                name=item.get("name"),
                model=item.get("model"),
                status=str(item.get("status", "Готов · USB")),
                battery=item.get("battery"),
                last_seen=item.get("last_seen"),
            )
        raise TypeError(f"Неподдерживаемый тип описания устройства: {type(item)!r}")


def is_needs_attention(row: DeviceRow) -> bool:
    """Определяет, требует ли устройство внимания оператора."""
    status_lower = (row.status or "").lower()
    attention_markers = (
        "нет связи",
        "отключ",
        "offline",
        "unauthorized",
        "внимани",
        "требует",
        "сбой",
        "ошибк",
        "питани",
        "не авторизован",
        "авторизац",
        "не подтверждён",
        "неоднознач",
    )
    if any(marker in status_lower for marker in attention_markers):
        return True
    if row.battery is not None and row.battery < 20:
        return True
    return False
