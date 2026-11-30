"""Инвентарь Парка, состояние телефона и действия из карточки."""

from __future__ import annotations

import logging
import sqlite3
import time
import tkinter as tk
from pathlib import Path
from tkinter import messagebox, simpledialog

from desktop.adb_client import has_transport_conflict, is_network_serial
from desktop.device_aliases import DeviceAliasError, DeviceAliasStore
from desktop.device_groups import DeviceGroupError
from desktop.device_links import DeviceLinkError
from desktop.link_service import is_valid_usb_device
from desktop.park_inventory import build_park_inventory
from desktop.phone_card_state import describe_phone_state
from desktop.phone_card_view import PhoneCardView
from desktop.scenario_scope import is_transport_id
from desktop.usb_setup_status import assess_usb_setup

logger = logging.getLogger(__name__)

PHONE_BATTERY_FRESH_SECONDS = 60

_CARD_USB_LABELS = {
    "ready": "Готов · USB", "unauthorized": "Ждёт авторизации",
    "offline": "Офлайн", "unverified": "USB не подтверждён",
    "ambiguous": "Неоднозначная запись ADB", "disconnected": "Нет связи",
}

_CARD_HUB_LABELS = {
    "available": "Привязан · Онлайн", "stale": "Привязан · Старые данные",
    "unlinked": "Не привязан", "unavailable": "Недоступен",
}

_CARD_REASONS = {
    "ADB_MISSING": "ADB недоступен.",
    "USB_AUTH_REQUIRED": "Подтвердите USB-отладку на телефоне.",
    "USB_OFFLINE": "Телефон не отвечает через ADB.",
    "USB_UNVERIFIED": "ADB не подтвердил USB-подключение.",
    "USB_AMBIGUOUS": "ADB видит несколько записей для этого телефона.",
    "USB_DISCONNECTED": "Подключите телефон по USB.",
    "DEVICE_BUSY": "Дождитесь завершения проверки телефона.",
    "SCRCPY_MISSING": "Для открытия экрана требуется scrcpy.",
}

_SCENARIO_USB_REASONS = {
    "unauthorized": _CARD_REASONS["USB_AUTH_REQUIRED"],
    "offline": _CARD_REASONS["USB_OFFLINE"],
    "unverified": _CARD_REASONS["USB_UNVERIFIED"],
    "ambiguous": _CARD_REASONS["USB_AMBIGUOUS"],
    "disconnected": _CARD_REASONS["USB_DISCONNECTED"],
}


class PhoneSection:
    """Инвентарь Парка, состояние телефона и действия из карточки."""

    def _init_phone_card(self, aliases_path: Path) -> None:
        self._accepted_device_names: dict[str, str] = {}
        self._device_aliases = DeviceAliasStore(aliases_path)
        try:
            self._local_device_names = self._device_aliases.list_aliases()
        except DeviceAliasError:
            self._local_device_names = {}
            logger.warning("Не удалось загрузить локальные имена телефонов")

    def _create_phone_card(self) -> None:
        self.phone_card = PhoneCardView(
            self.preview_grid.details_host,
            on_check=self._check_phone_from_card,
            on_open_screen=self._open_screen_from_card,
            on_diagnostics=self._show_phone_diagnostics,
            on_rename=self._rename_phone,
            on_network=self._open_network_from_card,
        )
        self.phone_card.pack(fill=tk.BOTH, expand=True)
        self.preview_grid.tree.bind("<<TreeviewSelect>>", self._refresh_phone_card, add="+")

    def _update_park_inventory(self) -> None:
        """Объединяет USB и Hub устройства в инвентарь ParkDevice и обновляет PreviewGrid."""
        mapping: dict[str, str] = {}
        if self._link_service is not None and self._link_service.registry is not None:
            try:
                mapping = {
                    link.hub_id: link.serial for link in self._link_service.registry.list()
                    if not is_network_serial(link.serial)
                }
            except (DeviceLinkError, OSError, sqlite3.Error):
                logger.warning("Не удалось прочитать сохранённые соответствия USB и Hub")

        usb_devices = [device for device in self._link_usb_devices if self.preview_grid._is_usb_device(device)]
        inventory = build_park_inventory(
            usb_devices,
            self._link_hub_devices,
            hub_to_usb=mapping,
            hub_stale=self._link_hub_stale,
        )
        self.preview_grid.set_inventory(inventory, usb_devices)
        self._refresh_phone_card()

    def _phone_usb_state(self, serial: str) -> str:
        devices = [device for device in self._link_usb_devices if device.serial == serial]
        status = assess_usb_setup(
            adb_available=True, inventory_state="ok", devices=devices,
        )["status"]
        return {"empty": "disconnected", "unavailable": "unverified"}.get(status, status)

    def _scenario_usb_blocker(self, serial: str) -> str | None:
        if not self.controller.adb_info.found:
            return _CARD_REASONS["ADB_MISSING"]
        if self._usb_inventory_state == "pending":
            return "Дождитесь обновления списка USB-устройств."
        if self._usb_inventory_state == "error":
            return "Не удалось получить список устройств ADB. Обновите список."
        status = self._phone_usb_state(serial)
        if status != "ready":
            return _SCENARIO_USB_REASONS[status]
        transport = next(device.transport_id for device in self._link_usb_devices if device.serial == serial)
        if not is_transport_id(transport):
            return "ADB не выдал идентификатор USB-сессии. Переподключите телефон."
        if has_transport_conflict(self._link_usb_devices, transport):
            return "ADB выдал один идентификатор сессии нескольким устройствам. Обновите список."
        return None

    def _phone_hub_state(self, serial: str) -> str:
        item = self.preview_grid.inventory_device(serial)
        if item is not None and item.hub_id is not None:
            if item.hub_stale:
                return "stale"
            return "available" if item.hub_online else "unavailable"
        service = self._link_service
        if service is None or service.registry is None:
            return "unavailable"
        try:
            hub_id = next((link.hub_id for link in service.registry.list() if link.serial == serial), None)
        except (DeviceLinkError, OSError, sqlite3.Error):
            return "unavailable"
        if hub_id is None:
            return "unlinked"
        return "unavailable"

    def _refresh_phone_card(self, _event: tk.Event | None = None) -> None:
        selection = self.park_view.tree.selection()
        row = self.park_view.get_device(selection[0]) if selection else None
        if row is None:
            self.phone_card.set_phone(None)
            return
        serial = row.device_id
        level, measured_at = self._phone_batteries.get(serial, (None, 0.0))
        busy = any(
            target["device_id"] == serial and target["status"] in {"queued", "running"}
            for target in (self._readiness_run or {}).get("targets", [])
        )
        state = describe_phone_state(
            usb_state=self._phone_usb_state(serial), hub_state=self._phone_hub_state(serial),
            adb_available=self.controller.adb_info.found, scrcpy_available=self.controller.scrcpy_info.found,
            battery=level, battery_stale=level is not None and (
                measured_at == 0 or time.monotonic() - measured_at >= PHONE_BATTERY_FRESH_SECONDS
            ),
            busy=busy,
        )
        state["can_configure_network"] = state["usb_state"] == "ready" and self.controller.adb_info.found
        state["usb_state"] = _CARD_USB_LABELS[state["usb_state"]]
        state["hub_state"] = _CARD_HUB_LABELS[state["hub_state"]]
        state["reason"] = _CARD_REASONS.get(state["reason"])
        blocker = self._scenario_usb_blocker(serial)
        if blocker is not None:
            state.update(can_check=False, reason=blocker)
        item = self.preview_grid.inventory_device(serial)
        if item is not None and item.usb_serial is None:
            state.update(battery=item.battery, battery_stale=item.hub_stale)
        try:
            groups = self._device_groups.list_groups()
        except DeviceGroupError:
            groups = {}
        snapshot = dict(
            state, device_id=serial, name=row.name or row.model, model=row.model,
            adb_available=self.controller.adb_info.found, scrcpy_available=self.controller.scrcpy_info.found,
            last_seen=row.last_seen, groups=[name for name, members in groups.items() if serial in members],
        )
        if snapshot != self.phone_card.get_phone():
            self.phone_card.set_phone(snapshot)

    def _check_phone_from_card(self, serial: str) -> None:
        self._refresh_phone_card()
        if self.phone_card.get_device_id() == serial and self.phone_card.is_check_enabled():
            self._open_scripts([serial], excluded=[])

    def _open_screen_from_card(self, serial: str) -> None:
        self._refresh_phone_card()
        if self.phone_card.get_device_id() == serial and self.phone_card.is_open_screen_enabled():
            self._open_park_screen(serial)

    def _open_network_from_card(self, serial: str) -> None:
        self.network_view.refresh()
        self.network_view.select_phone(serial)
        self.notebook.select(self.network_view)
        self._on_preview_tab_changed(None)

    def _show_phone_diagnostics(self, serial: str) -> None:
        self._preview_support_report(parent=self.root, serial=serial)

    def _rename_phone(self, serial: str) -> None:
        alias = simpledialog.askstring(
            "Имя телефона", "Локальное имя (до 60 символов). Пустое поле сбрасывает имя.",
            initialvalue=self._local_device_names.get(serial, ""), parent=self.root,
        )
        if alias is None:
            return
        try:
            self._device_aliases.set_alias(serial, alias.strip() or None)
            self._local_device_names = self._device_aliases.list_aliases()
        except ValueError:
            messagebox.showerror("Имя телефона", "Проверьте длину и символы имени.", parent=self.root)
            return
        except (DeviceAliasError, OSError):
            messagebox.showerror("Имя телефона", "Не удалось сохранить локальное имя.", parent=self.root)
            return
        self._sync_display_names()

    def _open_park_screen(self, serial: str) -> None:
        device = self.controller.get_device(serial)
        if device is None or not is_valid_usb_device(device):
            messagebox.showwarning(
                "Экран телефона", "Проверьте USB-подключение и авторизацию телефона.", parent=self.root,
            )
            return
        self._open_inspector_devices(
            [(serial, self._local_device_names.get(serial, self._accepted_device_names.get(serial)))],
            return_tab=self.park_view,
        )

    def _update_device_names(self, force_clear: bool = False) -> None:
        """Синхронизирует имена устройств с сервером для явных пар реестра."""
        if force_clear:
            self._accepted_device_names = {}
            self._sync_display_names()
            return

        names: dict[str, str] = {}
        if self._link_service is not None and self._link_service.registry is not None:
            try:
                links = self._link_service.registry.list()
            except Exception:
                links = []

            # Сопоставляем только с фактически принятыми именами сервера
            hub_names = {hdev.id: (hdev.name or hdev.id) for hdev in self._link_hub_devices}
            for link in links:
                if is_network_serial(link.serial):
                    continue
                dev = self.controller.get_device(link.serial)
                if dev and dev.is_network:
                    continue
                if link.hub_id in hub_names:
                    names[link.serial] = hub_names[link.hub_id]

        if names:
            self._accepted_device_names = names
        elif not self._link_hub_devices and self._links_url is not None:
            # Сохраняем имена при кратковременном сбое того же сервера
            pass
        else:
            self._accepted_device_names = {}

        self._sync_display_names()

    def _sync_display_names(self) -> None:
        self.park_view.set_names(self._local_device_names)
        self._update_park_inventory()
