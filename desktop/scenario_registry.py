"""Версионированные определения встроенных сценариев чтения по USB."""

from __future__ import annotations

from dataclasses import dataclass
import re
from types import MappingProxyType
from typing import Callable, Mapping

from desktop.account_warmup import run_account_warmup
from desktop.package_check import run_package_check
from desktop.phone_diagnostics import run_phone_diagnostics
from desktop.readiness_scenario import (
    FULL_DIAGNOSTICS, PHONE_DIAGNOSTICS, READINESS, USB_DIAGNOSTICS, run_readiness, run_usb_diagnostics,
)

from desktop.readiness_usb_probe import ANDROID_PACKAGE_ID

ScenarioValue = int | bool | str

@dataclass(frozen=True)
class ScenarioParameter:
    default: ScenarioValue
    minimum: int | None = None
    maximum: int | None = None
    pattern: re.Pattern[str] | None = None
    label: str | None = None

    def validate(self, name: str, value: object) -> ScenarioValue:
        key = name.replace("_", "-")
        if type(value) is not type(self.default):
            expected = {bool: "boolean", int: "integer", str: "text"}[type(self.default)]
            raise ValueError(f"--{key} must be {expected}")
        if self.minimum is not None and not self.minimum <= value <= self.maximum:
            raise ValueError(f"--{key} must be between {self.minimum} and {self.maximum}")
        if self.pattern is not None and not self.pattern.fullmatch(value):
            raise ValueError(f"--{key} has an invalid format")
        return value

    def describe(self) -> dict:
        result = {"type": type(self.default).__name__, "default": self.default}
        if self.minimum is not None:
            result.update(minimum=self.minimum, maximum=self.maximum)
        if self.pattern is not None:
            result["pattern"] = self.pattern.pattern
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

    def normalize(self, supplied: Mapping[str, object]) -> dict[str, ScenarioValue]:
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
        ),
        Scenario(
            FULL_DIAGNOSTICS, "1.0.0", "Диагностика телефона", run_phone_diagnostics,
            MappingProxyType({"min_battery": ScenarioParameter(20, 0, 100, label="Порог заряда (%)")}),
            catalog_description="USB, Android, экран, заряд и состояние батареи, память, хранилище и сеть.",
        ),
        Scenario(
            "package_check", "1.0.0", "Проверка приложения", run_package_check,
            MappingProxyType({
                "package": ScenarioParameter(
                    "com.android.settings", pattern=ANDROID_PACKAGE_ID, label="Пакет Android",
                ),
            }),
            catalog_description="Проверяет по имени пакета, установлено ли нужное приложение в основном профиле Android.",
        ),
        Scenario(
            "account_warmup", "1.0.0", "Прогрев аккаунтов", run_account_warmup,
            MappingProxyType({
                "mode": ScenarioParameter("pool", label="Режим (pool / single)"),
                "accounts_pool": ScenarioParameter("accounts.txt", label="Файл пула аккаунтов"),
                "login": ScenarioParameter("", label="Логин (для single)"),
                "password": ScenarioParameter("", label="Пароль (для single)"),
                "platform": ScenarioParameter("browser", label="Платформа (browser / youtube / telegram / vk / tiktok)"),
                "duration_cycles": ScenarioParameter(5, minimum=1, maximum=100, label="Циклов активности"),
                "required_country": ScenarioParameter("", label="Страна прокси (NL, US, ANY_FOREIGN или пусто)"),
            }),
            catalog_description="Авторизация и поведенческий прогрев аккаунтов (браузер, соцсети) через пул или одиночный ввод.",
        ),
    )
})
