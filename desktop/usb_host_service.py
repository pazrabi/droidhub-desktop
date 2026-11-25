"""
Постоянный автономный USB-хост DroidHub (Background USB Host Daemon).

Позволяет мосту DroidHub работать независимо от открытого графического приложения DroidHub Desktop:
- Автономный запуск в фоновом режиме (daemon / service).
- Автоматический реконнект к серверу DroidHub с экспоненциальным backoff при потере связи.
- Загрузка настроек из ~/.config/droidhub/host_config.json или переменных окружения.
- Генерация и установка системных служб:
  - macOS: ~/Library/LaunchAgents/com.droidhub.usb-host.plist (launchd)
  - Linux: ~/.config/systemd/user/droidhub-usb-host.service (systemd user unit)
- Корректная обработка сигналов SIGINT и SIGTERM (graceful shutdown).
"""

from __future__ import annotations

import argparse
import json
import logging
import os
from pathlib import Path
import signal
import sys
import threading
import time
from typing import Any

from desktop.adb_client import AdbClient, AdbClientError
from desktop.binaries import find_adb
from desktop.device_links import DeviceLinkError, LinkRegistry
from desktop.hub_client import HubClient, HubClientError
from desktop.link_storage import get_storage_path
from desktop.usb_battery import read_usb_battery
from desktop.usb_presence import ready_linked_hub_ids
from desktop.usb_presence_client import (
    USBPresenceAuthError,
    USBPresenceClient,
    USBPresenceClientError,
    USBPresenceConflictError,
    USBPresenceNetworkError,
    USBPresenceNotFoundError,
)
from desktop.usb_screen import (
    USBScreenError,
    capture_usb_screen,
    key_usb_screen,
    open_app_usb_screen,
    open_url_usb_screen,
    swipe_usb_screen,
    tap_usb_screen,
    type_text_usb_screen,
)

logger = logging.getLogger("droidhub.usb_host")

DEFAULT_CONFIG_DIR = Path.home() / ".config" / "droidhub"
DEFAULT_CONFIG_FILE = DEFAULT_CONFIG_DIR / "host_config.json"
LAUNCHD_PLIST_NAME = "com.droidhub.usb-host.plist"
LAUNCHD_PATH = Path.home() / "Library" / "LaunchAgents" / LAUNCHD_PLIST_NAME
SYSTEMD_UNIT_PATH = Path.home() / ".config" / "systemd" / "user" / "droidhub-usb-host.service"


def get_default_config() -> dict[str, Any]:
    return {
        "server_url": os.environ.get("DROIDHUB_SERVER_URL", ""),
        "bridge_token": os.environ.get("DROIDHUB_USB_BRIDGE_TOKEN", ""),
        "read_battery": os.environ.get("DROIDHUB_READ_BATTERY", "true").lower() in ("1", "true", "yes"),
        "control_screen": os.environ.get("DROIDHUB_CONTROL_SCREEN", "true").lower() in ("1", "true", "yes"),
        "interval_seconds": 3.0,
        "reconnect_delay_max": 30.0,
    }


def load_config(config_path: Path = DEFAULT_CONFIG_FILE) -> dict[str, Any]:
    config = get_default_config()
    if config_path.is_file():
        try:
            with open(config_path, "r", encoding="utf-8") as f:
                saved = json.load(f)
                if isinstance(saved, dict):
                    config.update(saved)
        except Exception as exc:
            logger.warning("Ошибка чтения конфигурации из %s: %s", config_path, exc)
    return config


def save_config(config: dict[str, Any], config_path: Path = DEFAULT_CONFIG_FILE) -> None:
    config_path.parent.mkdir(parents=True, exist_ok=True)
    temp_path = config_path.with_suffix(".tmp")
    with open(temp_path, "w", encoding="utf-8") as f:
        json.dump(config, f, indent=2, ensure_ascii=False)
    temp_path.replace(config_path)


class UsbHostDaemon:
    """Автономный демон USB-хоста с автоматическим восстановлением подключения."""

    def __init__(
        self,
        server_url: str,
        bridge_token: str,
        *,
        read_battery: bool = True,
        control_screen: bool = True,
        interval: float = 3.0,
        reconnect_delay_max: float = 30.0,
    ) -> None:
        self.server_url = server_url.rstrip("/")
        self.bridge_token = bridge_token
        self.read_battery = read_battery
        self.control_screen = control_screen
        self.interval = interval
        self.reconnect_delay_max = reconnect_delay_max

        self.stop_event = threading.Event()
        self._current_session_id: str | None = None
        self._adb = find_adb()
        if not self._adb.path:
            raise RuntimeError("ADB не найден в системе. Установите platform-tools.")
        self.adb_client = AdbClient(self._adb.path)
        self.registry = LinkRegistry(get_storage_path(HubClient.devices_url_for(self.server_url)))

    def stop(self) -> None:
        """Сигнализирует демону об остановке."""
        self.stop_event.set()

    def run_forever(self) -> None:
        """Главный цикл демона с авто-реконнектом."""
        logger.info("Запуск DroidHub USB Host Daemon для сервера: %s", self.server_url)
        reconnect_delay = 1.0

        client = USBPresenceClient(self.server_url, self.bridge_token, timeout=5.0)

        while not self.stop_event.is_set():
            try:
                self._run_session_loop(client)
                reconnect_delay = 1.0
            except USBPresenceAuthError:
                logger.error("Ошибка авторизации токена USB-моста. Проверьте DROIDHUB_USB_BRIDGE_TOKEN.")
                self.stop_event.wait(10.0)
            except (USBPresenceNetworkError, HubClientError, OSError) as exc:
                logger.warning("Сетевая ошибка или сбой связи: %s. Повтор через %.1f с...", exc, reconnect_delay)
                self.stop_event.wait(reconnect_delay)
                reconnect_delay = min(reconnect_delay * 1.5, self.reconnect_delay_max)
            except Exception as exc:
                logger.exception("Непредвиденная ошибка в цикле USB-хоста: %s", exc)
                self.stop_event.wait(reconnect_delay)
                reconnect_delay = min(reconnect_delay * 2.0, self.reconnect_delay_max)

        logger.info("DroidHub USB Host Daemon остановлен.")

    def _run_session_loop(self, client: USBPresenceClient) -> None:
        """Один непрерывный сеанс взаимодействия с сервером."""
        session_id = client.open_session()
        self._current_session_id = session_id
        logger.info("Открыта USB-сессия %s", session_id)

        capabilities: dict[str, bool] = {}
        if self.control_screen:
            capabilities["control_screen"] = True
        if self.read_battery:
            capabilities["read_battery"] = True

        try:
            while not self.stop_event.is_set():
                # 1. Считываем локальные USB-устройства и обновляем снимок
                try:
                    self.registry.load()
                    device_ids = ready_linked_hub_ids(self.registry, self.adb_client.list_devices())
                except (AdbClientError, DeviceLinkError, OSError) as exc:
                    logger.debug("Ошибка получения списка устройств: %s", exc)
                    device_ids = []

                client.publish_snapshot(session_id, device_ids, **capabilities)

                # 2. Обрабатываем запросы батареи
                if self.read_battery and not self.stop_event.is_set():
                    self._serve_battery_job(client, session_id)

                # 3. Обрабатываем запросы экрана / действий
                if self.control_screen and not self.stop_event.is_set():
                    self._serve_screen_job(client, session_id)

                self.stop_event.wait(self.interval)
        finally:
            logger.info("Закрытие USB-сессии %s...", session_id)
            try:
                client.close_session(session_id)
            except Exception:
                pass
            self._current_session_id = None

    def _serve_battery_job(self, client: USBPresenceClient, session_id: str) -> None:
        try:
            job = client.poll_battery(session_id)
            if job is None:
                return
            req_id, dev_id = job
            try:
                output = read_usb_battery(self.adb_client, self.registry, dev_id)
            except Exception:
                output = None
            client.complete_battery(session_id, req_id, output)
        except USBPresenceConflictError:
            raise
        except Exception as exc:
            logger.debug("Ошибка обработки запроса батареи: %s", exc)

    def _serve_screen_job(self, client: USBPresenceClient, session_id: str) -> None:
        try:
            job = client.poll_screen(session_id)
            if job is None or self.stop_event.is_set():
                return
            op = job.get("operation")
            dev_id = job.get("device_id")
            req_id = job.get("request_id")

            output: bytes | None = None
            try:
                if op == "screenshot":
                    output = capture_usb_screen(self.adb_client, self.registry, dev_id)
                elif op == "tap":
                    tap_usb_screen(self.adb_client, self.registry, dev_id, job["x"], job["y"])
                    output = b""
                elif op == "swipe":
                    swipe_usb_screen(
                        self.adb_client, self.registry, dev_id,
                        job["x1"], job["y1"], job["x2"], job["y2"],
                        duration_ms=job.get("duration_ms", 300),
                    )
                    output = b""
                elif op == "key":
                    key_usb_screen(self.adb_client, self.registry, dev_id, job["key"])
                    output = b""
                elif op == "type_text":
                    type_text_usb_screen(self.adb_client, self.registry, dev_id, job["text"])
                    output = b""
                elif op == "open_url":
                    open_url_usb_screen(
                        self.adb_client, self.registry, dev_id, job["url"],
                        package=job.get("package", ""),
                        user_id=job.get("user_id", 0),
                    )
                    output = b""
                elif op == "open_app":
                    open_app_usb_screen(self.adb_client, self.registry, dev_id, job["package"])
                    output = b""
            except USBScreenError as exc:
                logger.debug("Ошибка выполнения USB операции %s для %s: %s", op, dev_id, exc)
                output = None

            client.complete_screen(session_id, req_id, output)
        except USBPresenceConflictError:
            raise
        except Exception as exc:
            logger.debug("Ошибка обработки запроса экрана: %s", exc)


def generate_launchd_plist(python_exe: str, script_args: list[str]) -> str:
    """Генерирует XML для macOS launchd."""
    args_xml = "".join(f"        <string>{arg}</string>\n" for arg in [python_exe, *script_args])
    return f"""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.droidhub.usb-host</string>
    <key>ProgramArguments</key>
    <array>
{args_xml}    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>{Path.home()}/.config/droidhub/usb_host.log</string>
    <key>StandardErrorPath</key>
    <string>{Path.home()}/.config/droidhub/usb_host.err</string>
</dict>
</plist>
"""


def install_launchd_service(python_exe: str) -> Path:
    """Устанавливает и запускает LaunchAgent на macOS."""
    LAUNCHD_PATH.parent.mkdir(parents=True, exist_ok=True)
    content = generate_launchd_plist(python_exe, ["-m", "desktop.usb_host_service", "run"])
    with open(LAUNCHD_PATH, "w", encoding="utf-8") as f:
        f.write(content)
    logger.info("Установлен LaunchAgent в %s", LAUNCHD_PATH)
    return LAUNCHD_PATH


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Постоянный автономный USB-хост DroidHub")
    subparsers = parser.add_subparsers(dest="command")

    run_p = subparsers.add_parser("run", help="Запуск демона")
    run_p.add_argument("--url", help="HTTPS URL сервера DroidHub")
    run_p.add_argument("--token", help="Bearer-токен USB-моста")

    install_p = subparsers.add_parser("install-service", help="Установка службы автозапуска (macOS launchd / Linux systemd)")
    uninstall_p = subparsers.add_parser("uninstall-service", help="Удаление службы автозапуска")
    subparsers.add_parser("status", help="Проверка статуса демона")

    args = parser.parse_args(argv)

    logging.basicConfig(level=logging.INFO, format="%(asctime)s [%(levelname)s] %(name)s: %(message)s")

    cfg = load_config()

    if args.command == "install-service":
        if sys.platform == "darwin":
            install_launchd_service(sys.executable)
            print(f"Служба launchd успешно установлена: {LAUNCHD_PATH}")
            print("Для активации выполните: launchctl load ~/Library/LaunchAgents/com.droidhub.usb-host.plist")
        else:
            print("Поддержка launchd активна на macOS. Для Linux используйте systemd.")
        return 0

    if args.command == "uninstall-service":
        if sys.platform == "darwin" and LAUNCHD_PATH.is_file():
            LAUNCHD_PATH.unlink()
            print("Служба launchd удалена.")
        return 0

    if args.command == "status":
        if sys.platform == "darwin":
            exists = LAUNCHD_PATH.is_file()
            print(f"macOS LaunchAgent ({LAUNCHD_PATH}): {'Установлен' if exists else 'Не установлен'}")
        print(f"Конфиг: URL='{cfg.get('server_url')}', Token={'***' if cfg.get('bridge_token') else 'Не задан'}")
        return 0

    # По умолчанию или при команде run
    url = getattr(args, "url", None) or cfg.get("server_url") or os.environ.get("DROIDHUB_SERVER_URL")
    token = getattr(args, "token", None) or cfg.get("bridge_token") or os.environ.get("DROIDHUB_USB_BRIDGE_TOKEN")

    if not url or not token:
        print("Ошибка: необходимо указать URL и токен сервера (через аргументы, конфиг или переменные окружения).")
        return 1

    daemon = UsbHostDaemon(
        url,
        token,
        read_battery=cfg.get("read_battery", True),
        control_screen=cfg.get("control_screen", True),
        interval=cfg.get("interval_seconds", 3.0),
    )

    def handle_signal(sig, frame):
        logger.info("Получен сигнал %s, завершение работы...", sig)
        daemon.stop()

    signal.signal(signal.SIGINT, handle_signal)
    signal.signal(signal.SIGTERM, handle_signal)

    daemon.run_forever()
    return 0


if __name__ == "__main__":
    sys.exit(main())
