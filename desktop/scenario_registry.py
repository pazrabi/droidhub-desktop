"""Версионированные определения встроенных сценариев чтения по USB."""

from __future__ import annotations

from dataclasses import dataclass
import re
from types import MappingProxyType
from typing import Callable, Mapping

from desktop.account_warmup import run_vault_account_warmup
from desktop.google_warmup import REGION_PROFILES, run_google_warmup, run_phone_geo_setup
from desktop.package_check import run_package_check
from desktop.phone_diagnostics import run_phone_diagnostics
from desktop.readiness_scenario import (
    FULL_DIAGNOSTICS, PHONE_DIAGNOSTICS, READINESS, USB_DIAGNOSTICS, run_readiness, run_usb_diagnostics,
)

from desktop.readiness_usb_probe import ANDROID_PACKAGE_ID
from desktop.settings_check import run_settings_check

ScenarioValue = int | bool | str

@dataclass(frozen=True)
class ScenarioParameter:
    default: ScenarioValue
    minimum: int | None = None
    maximum: int | None = None
    pattern: re.Pattern[str] | None = None
    label: str | None = None
    choices: tuple[str, ...] | None = None

    def validate(self, name: str, value: object) -> ScenarioValue:
        key = name.replace("_", "-")
        if type(value) is not type(self.default):
            expected = {bool: "boolean", int: "integer", str: "text"}[type(self.default)]
            raise ValueError(f"--{key} must be {expected}")
        if self.minimum is not None and not self.minimum <= value <= self.maximum:
            raise ValueError(f"--{key} must be between {self.minimum} and {self.maximum}")
        if self.choices is not None and value not in self.choices:
            raise ValueError(f"--{key} must be one of: {', '.join(self.choices)}")
        if self.pattern is not None and not self.pattern.fullmatch(value):
            raise ValueError(f"--{key} has an invalid format")
        return value

    def describe(self) -> dict:
        result = {"type": type(self.default).__name__, "default": self.default}
        if self.minimum is not None:
            result.update(minimum=self.minimum, maximum=self.maximum)
        if self.pattern is not None:
            result["pattern"] = self.pattern.pattern
        if self.choices is not None:
            result["choices"] = list(self.choices)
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
    max_targets: int | None = None

    def validate_targets(self, targets: list[str]) -> None:
        if self.max_targets is not None and len(targets) > self.max_targets:
            raise ValueError(f"Сценарий «{self.title}» принимает не более {self.max_targets} целей.")

    def validate_execution_scope(
        self, transport_ids: dict | None, execution_plan: dict | None, parameters: Mapping[str, ScenarioValue],
    ) -> None:
        uses_input = "usb_input" in self.required_capabilities or parameters.get("check_control") is True
        if uses_input and (
            not transport_ids or not (execution_plan or {}).get("adb_server_instance")
        ):
            raise ValueError("Для ввода подтвердите USB-сессию и экземпляр ADB.")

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
            FULL_DIAGNOSTICS, "1.1.0", "Диагностика телефона", run_phone_diagnostics,
            MappingProxyType({
                "min_battery": ScenarioParameter(20, 0, 100, label="Порог заряда (%)"),
                "check_control": ScenarioParameter(False, label="Проверить управление (откроет настройки Android)"),
            }),
            catalog_description="USB, Android, экран, батарея, память, хранилище, сеть и проба управления.",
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
            "settings_check", "1.0.0", "Проверка экрана настроек", run_settings_check,
            MappingProxyType({}),
            required_capabilities=("authorized_usb", "usb_input"),
        ),
        Scenario(
            "account_warmup", "1.2.0", "Прогрев аккаунтов", run_vault_account_warmup,
            MappingProxyType({
                "account_entry_id": ScenarioParameter(
                    "", pattern=re.compile(r"[0-9a-f]{32}"), label="ID записи в Хранилище",
                ),
                "platform": ScenarioParameter(
                    "browser",
                    choices=("browser", "youtube", "telegram", "vk", "tiktok", "instagram"),
                    label="Площадка",
                ),
                "duration_cycles": ScenarioParameter(5, minimum=1, maximum=100, label="Циклов активности"),
                "required_country": ScenarioParameter(
                    "",
                    choices=(
                        "", "ANY_FOREIGN", "US", "BG", "DE", "NL", "GB", "FR",
                        "IT", "ES", "PL", "TR", "KZ", "FI", "SE", "CA", "JP", "SG", "AU",
                    ),
                    pattern=re.compile(r"(?:[A-Z]{2}|ANY_FOREIGN)?"),
                    label="Страна прокси",
                ),
            }),
            catalog_description="Выберите один телефон и аккаунт из Хранилища прямо в форме.",
            required_capabilities=("authorized_usb", "usb_input"),
            max_targets=1,
        ),
        Scenario(
            "google_warmup", "1.1.0", "Прогрев Google-аккаунта", run_google_warmup,
            MappingProxyType({
                "account_entry_id": ScenarioParameter(
                    "", pattern=re.compile(r"[0-9a-f]{32}"), label="ID записи в Хранилище",
                ),
                "region": ScenarioParameter(
                    "US",
                    choices=tuple(REGION_PROFILES.keys()),
                    pattern=re.compile("|".join(REGION_PROFILES.keys())),
                    label="Регион прогрева",
                ),
                "target_days": ScenarioParameter(
                    7, minimum=1, maximum=30, label="Срок отлеги (дней)",
                ),
                "session_minutes": ScenarioParameter(
                    5, minimum=1, maximum=60, label="Длительность сессии (мин)",
                ),
                "auth_route": ScenarioParameter(
                    "android_settings",
                    choices=("android_settings", "browser"),
                    pattern=re.compile(r"android_settings|browser"),
                    label="Способ входа в Google",
                ),
                "strict_env": ScenarioParameter(
                    True, label="Проверять обстановку телефона (часовой пояс и язык)",
                ),
                "force_session": ScenarioParameter(
                    False, label="Пропустить паузу дня (тестовый запуск)",
                ),
                "tg_notify": ScenarioParameter(
                    False, label="Отправлять уведомления и алерты в Telegram",
                ),
            }),
            catalog_description="Тяжёлый многодневный прогрев Google-аккаунта с 2FA, контролем IP, активного аккаунта и алертами в Telegram.",
            required_capabilities=("authorized_usb", "usb_input"),
            max_targets=1,
        ),
        Scenario(
            "phone_geo_setup", "1.0.0", "Настройка гео телефона", run_phone_geo_setup,
            MappingProxyType({
                "region": ScenarioParameter(
                    "US",
                    choices=tuple(REGION_PROFILES.keys()),
                    pattern=re.compile("|".join(REGION_PROFILES.keys())),
                    label="Целевое гео",
                ),
                "check_network": ScenarioParameter(
                    False, label="Проверить совпадение IP в модуле «Сеть»",
                ),
            }),
            catalog_description="Автоматически настраивает часовой пояс, локаль и формат времени телефона под выбранное гео.",
            required_capabilities=("authorized_usb", "usb_input"),
        ),
    )
})
