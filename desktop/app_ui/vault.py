"""Подключение вкладки «Хранилище» и выбор сохранённого HTTP-прокси."""

from __future__ import annotations

import tkinter as tk

from desktop.vault_store import VaultStore
from desktop.vault_view import VaultView, choose_http_proxy


class VaultSection:
    """Предоставляет вкладку и выбор прокси из того же хранилища."""

    def _create_vault_widgets(self) -> None:
        self.vault_store = VaultStore(allow_prompt=True)
        self.vault_view = VaultView(self.notebook, store=self.vault_store)

    def _choose_saved_http_proxy(self, parent: tk.Misc) -> str | None:
        return choose_http_proxy(parent, self.vault_store)
