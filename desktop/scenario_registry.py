"""Версионированные определения встроенных сценариев чтения по USB."""

from __future__ import annotations

from dataclasses import dataclass
from types import MappingProxyType
from typing import Callable, Mapping

from desktop.phone_diagnostics import run_phone_diagnostics
from desktop.readiness_scenario import (
    PHONE_DIAGNOSTICS, READINESS, USB_DIAGNOSTICS, run_readiness, run_usb_diagnostics,
)


@dataclass(frozen=True)
class ScenarioParameter:
    default: int | bool
    minimum: int | None = None
    maximum: int | None = None

    def validate(self, name: str, value: object) -> int | bool:
        key = name.replace("_", "-")
        if type(value) is not type(self.default):
            expected = "boolean" if type(self.default) is bool else "integer"
            raise ValueError(f"--{key} must be {expected}")
        if self.minimum is not None and not self.minimum <= value <= self.maximum:
            raise ValueError(f"--{key} must be between {self.minimum} and {self.maximum}")
        return value

    def describe(self) -> dict:
        result = {"type": type(self.default).__name__, "default": self.default}
        if self.minimum is not None:
            result.update(minimum=self.minimum, maximum=self.maximum)
        return result


@dataclass(frozen=True)
class Scenario:
    id: str
    version: str
    title: str
    handler: Callable[..., dict]
    parameters: Mapping[str, ScenarioParameter]
    required_capabilities: tuple[str, ...] = ("authorized_usb",)
    catalog_description: str | None = None

    def normalize(self, supplied: Mapping[str, object]) -> dict[str, int | bool]:
        unsupported = supplied.keys() - self.parameters.keys()
        if unsupported:
            key = min(unsupported).replace("_", "-")
            raise ValueError(f"--{key} is unavailable for {self.id}")
        return {
            name: field.validate(name, supplied.get(name, field.default))
            for name, field in self.parameters.items()
        }

    def describe(self) -> dict:
        return {
            "id": self.id,
            "version": self.version,
            "title": self.title,
            "required_capabilities": list(self.required_capabilities),
            "parameters": {name: field.describe() for name, field in self.parameters.items()},
        }


SCENARIOS = MappingProxyType({
    scenario.id: scenario for scenario in (
        Scenario(
            READINESS, "1.0.0", "Проверка готовности", run_readiness,
            MappingProxyType({"min_battery": ScenarioParameter(20, 0, 100)}),
        ),
        Scenario(
            USB_DIAGNOSTICS, "1.0.0", "Диагностика USB", run_usb_diagnostics,
            MappingProxyType({"check_frame": ScenarioParameter(False)}),
        ),
        Scenario(
            PHONE_DIAGNOSTICS, "1.0.0", "Диагностика телефона", run_phone_diagnostics,
            MappingProxyType({}),
            catalog_description="USB, Android, экран, батарея, память и сеть. Результат по каждой проверке.",
        ),
    )
})
