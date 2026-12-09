"""Точка входа настольного контроллера DroidHub."""

from __future__ import annotations

import logging
import sys
from collections.abc import Callable
from pathlib import Path

# Добавляем корень проекта в sys.path, если desktop/main.py запущен напрямую
repo_root = str(Path(__file__).resolve().parent.parent)
if repo_root not in sys.path:
    sys.path.insert(0, repo_root)

import tkinter as tk

from desktop.build_metadata import installed_build_metadata
from desktop.controller import AppController
from desktop.hub_client import HubClient, HubClientError, HubDevice
from desktop.hub_connection_settings import HubConnectionStore, HubSettingsError, MacOSKeychain
from desktop.hub_preflight import run_hub_preflight
from desktop.macos_hub_inventory import bundled_inventory
from desktop.ui import DEFAULT_HUB_URL, DesktopApp


logging.basicConfig(
    level=logging.INFO,
    format="%(asctime)s [%(levelname)s] %(name)s: %(message)s",
)
logger = logging.getLogger("desktop")


def _bundled_hub_reader() -> Callable[[], list[HubDevice]] | None:
    try:
        inventory = bundled_inventory()
    except HubClientError as exc:
        message = str(exc)

        def invalid_bundle() -> list[HubDevice]:
            raise HubClientError(message)

        return invalid_bundle
    return inventory.list_devices if inventory is not None else None


def _hub_command(*, provision: bool) -> int:
    store = HubConnectionStore(keychain=MacOSKeychain(allow_prompt=True))
    try:
        if provision:
            token = sys.stdin.buffer.readline(4097).strip()
            if not token or len(token) > 4096:
                print("Ожидается токен Hub через stdin.", file=sys.stderr)
                return 2
            url = DEFAULT_HUB_URL
            secret = token.decode("ascii")
        else:
            settings = store.load()
            if not settings.connect_on_startup:
                print("Фоновое подключение Hub отключено.", file=sys.stderr)
                return 2
            url = settings.url or DEFAULT_HUB_URL
            secret = store.read_token(url)

        devices = HubClient(url, secret).list_devices()
        if provision:
            store.save_verified(url, secret, True)
    except (UnicodeError, HubClientError, HubSettingsError):
        print("Не удалось подтвердить подключение Hub или доступ к Связке ключей.", file=sys.stderr)
        return 1
    print(f"Hub подключён. Устройств: {len(devices)}.")
    return 0


def main() -> int:
    """Запуск приложения DroidHub Desktop."""
    if len(sys.argv) == 3 and sys.argv[1] == "--scenario-worker":
        from desktop.scenario_worker import worker_entry

        return worker_entry(Path(sys.argv[2]))
    if sys.argv[1:] in (["--provision-telegram"], ["--check-telegram"]):
        from desktop.telegram_notifications import connection_command

        return connection_command(provision=sys.argv[1] == "--provision-telegram")
    if sys.argv[1:2] == ["--autonomy"]:
        from desktop.autonomy import main as autonomy_main

        def hub_check():
            reader = _bundled_hub_reader()
            if reader is not None:
                return reader()
            store = HubConnectionStore()
            settings = store.load()
            if not settings.connect_on_startup:
                raise HubSettingsError("Подключение Hub отключено.")
            url = settings.url or DEFAULT_HUB_URL
            return HubClient(url, store.read_token(url)).list_devices()

        executable = Path(sys.executable)
        bundled_adb = executable.parent.parent / "Resources" / "tools" / "adb"
        return autonomy_main(sys.argv[2:], hub_check=hub_check,
                             default_adb=bundled_adb if bundled_adb.is_file() else None)
    if sys.argv[1:] in (["--check-vault"], ["--check-vault-noninteractive"]):
        from desktop.vault_store import VaultError, VaultStore

        try:
            grouped = VaultStore(allow_prompt=sys.argv[1] == "--check-vault").folders()
        except VaultError as exc:
            print(exc, file=sys.stderr)
            return 1
        print(f"Записей в хранилище: {sum(map(len, grouped.values()))}.")
        return 0
    if sys.argv[1:] == ["--build-info"]:
        try:
            metadata = installed_build_metadata()
        except OSError:
            metadata = None
        if metadata is None:
            print("Паспорт собранного приложения недоступен.", file=sys.stderr)
            return 1
        print(metadata, end="")
        return 0
    if sys.argv[1:] == ["--provision-hub"]:
        return _hub_command(provision=True)
    if sys.argv[1:] == ["--check-hub"]:
        return _hub_command(provision=False)
    if sys.argv[1:] == ["--check-hub-noninteractive"]:
        store = HubConnectionStore(keychain=MacOSKeychain(allow_prompt=False))
        reader = _bundled_hub_reader()
        default_key = HubClient.server_key_for(DEFAULT_HUB_URL)

        def load_settings() -> tuple[str, bool]:
            settings = store.load()
            return settings.url or DEFAULT_HUB_URL, settings.connect_on_startup

        def read_token(url: str) -> str | None:
            if reader is not None and HubClient.server_key_for(url) == default_key:
                return None
            return store.read_token(url)

        def list_devices(url: str, token: str | None) -> list[HubDevice]:
            if token is None and reader is not None:
                return reader()
            return HubClient(url, token).list_devices()

        return run_hub_preflight(
            load_settings=load_settings,
            read_token=read_token,
            list_devices=list_devices,
            output=sys.stdout,
            errors=sys.stderr,
        )

    try:
        root = tk.Tk()
    except tk.TclError as exc:
        print("=" * 60)
        print("Ошибка инициализации графической подсистемы (Tkinter):")
        print(f"  {exc}")
        print()
        print("Графический дисплей не обнаружен.")
        print("Приложение DroidHub Desktop предназначено для запуска на macOS или Windows")
        print("с установленным графическим окружением.")
        print()
        # Вывод краткой диагностики в консоль
        controller = AppController()
        print(f"Статус ADB: {controller.adb_info.path if controller.adb_info.found else 'Не найден'}")
        print(f"Статус scrcpy: {controller.scrcpy_info.path if controller.scrcpy_info.found else 'Не найден'}")
        print("=" * 60)
        return 1

    try:
        app = DesktopApp(root, hub_inventory=_bundled_hub_reader())
        if root.tk.call("tk", "windowingsystem") == "aqua":
            root.tk.createcommand("::tk::mac::Quit", app.on_close)
        root.mainloop()
        return 0
    except KeyboardInterrupt:
        logger.info("Получен сигнал прерывания, завершение работы...")
        return 0
    except Exception as exc:
        logger.exception("Критическая ошибка работы приложения: %s", exc)
        return 1


if __name__ == "__main__":
    sys.exit(main())
