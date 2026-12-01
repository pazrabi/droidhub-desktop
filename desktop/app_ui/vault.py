"""Подключение вкладки «Хранилище» и выбор сохранённых записей."""

from __future__ import annotations

import tkinter as tk

from desktop.vault_store import VaultStore
from desktop.vault_view import (
    VaultView,
    choose_account,
    choose_http_proxy,
    choose_vless_proxy,
)


class VaultSection:
    """Предоставляет вкладку и выбор записей из того же хранилища."""

    def _create_vault_widgets(self) -> None:
        self.vault_store = VaultStore(allow_prompt=True)
        self.vault_view = VaultView(self.notebook, store=self.vault_store)

    def _choose_saved_http_proxy(self, parent: tk.Misc) -> str | None:
        return choose_http_proxy(parent, self.vault_store)

    def _choose_saved_account(self, parent: tk.Misc) -> str | None:
        return choose_account(parent, self.vault_store)

    def _choose_saved_vless_proxy(self, parent: tk.Misc) -> str | None:
        return choose_vless_proxy(parent, self.vault_store)
