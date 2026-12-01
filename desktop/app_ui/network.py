"""Подключение вкладки «Сеть» к устройствам главного окна."""

from __future__ import annotations

import tkinter as tk
from collections.abc import Callable

from desktop.adb_client import AdbClient
from desktop.network_service import NetworkService
from desktop.network_view import NetworkView


class NetworkSection:
    """Создаёт вкладку сети и открывает настройки выбранного телефона."""

    def _create_network_widgets(
        self, *, get_saved_proxy: Callable[[tk.Misc], str | None],
        get_saved_vless: Callable[[tk.Misc], str | None],
    ) -> None:
        self.network_service = NetworkService()
        self.network_view = NetworkView(
            self.notebook,
            service=self.network_service,
            get_adb=self._network_adb_client,
            get_devices=lambda: list(self._link_usb_devices),
            get_device_label=lambda serial: (
                self._local_device_names.get(serial)
                or self._accepted_device_names.get(serial)
                or serial
            ),
            get_saved_proxy=get_saved_proxy,
            get_saved_vless=get_saved_vless,
        )

    def _network_adb_client(self) -> AdbClient | None:
        adb = self.controller.adb_info
        return AdbClient(adb.path) if adb.found and adb.path else None

    def _open_network_from_card(self, serial: str) -> None:
        self.network_view.refresh()
        self.network_view.select_phone(serial)
        self.notebook.select(self.network_view)
        self._on_preview_tab_changed(None)
