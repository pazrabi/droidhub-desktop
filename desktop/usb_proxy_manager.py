"""
Менеджер изолированных прокси-туннелей через USB (UsbProxyManager).

Обеспечивает индивидуальную маршрутизацию трафика каждого подключенного по USB телефона:
- На Mac поднимается локальный шлюз (127.0.0.1:1081, 1082, ...) под каждый телефон.
- Шлюз заворачивает трафик во внешний SOCKS5/HTTP прокси с авторизацией.
- В телефон пробрасывается порт через `adb reverse tcp:1080 tcp:<local_port>`.
- Телефон подключается к 127.0.0.1:1080 без логина/пароля (например, через NekoBox TUN).
- Функция verify_device_ip проверяет внешний IP непосредственно с устройства.
"""

from __future__ import annotations

import logging
import os
from pathlib import Path
import re
import socket
import subprocess
from typing import Any, Dict, Optional

from desktop.adb_client import AdbClient
from desktop.process_flags import NO_CONSOLE

logger = logging.getLogger("droidhub.usb_proxy_manager")

BASE_LOCAL_PORT = 1081
MAX_PORT = 1199


class UsbProxyTunnelError(Exception):
    """Ошибка управления USB-туннелем прокси."""


class UsbProxyManager:
    """Управляет пулом локальных прокси-туннелей и adb reverse для USB-устройств."""

    def __init__(
        self,
        base_local_port: int = BASE_LOCAL_PORT,
        max_port: int = 65535,
        gost_binary_path: str | Path | None = None,
        adb_path: str = "adb",
    ) -> None:
        self.base_local_port = base_local_port
        self.max_port = max_port
        self.gost_binary_path = str(gost_binary_path) if gost_binary_path else self._find_gost()
        self.adb_path = adb_path
        self.active_tunnels: Dict[str, dict[str, Any]] = {}  # serial -> {local_port, process, upstream_url, ip}

    def _find_gost(self) -> str:
        """Ищет бинарный файл gost в локальных путях проекта или в PATH."""
        candidates = [
            Path(__file__).parent / "bin" / "gost",
            Path.home() / "tools" / "gost",
            Path("/usr/local/bin/gost"),
            Path("/opt/homebrew/bin/gost"),
        ]
        for p in candidates:
            if p.is_file() and os.access(p, os.X_OK):
                return str(p)
        return "gost"

    def _is_port_in_use(self, port: int) -> bool:
        """Проверяет, занят ли TCP порт локально."""
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            return s.connect_ex(("127.0.0.1", port)) == 0

    def _get_free_local_port(self) -> int:
        used_ports = {info["local_port"] for info in self.active_tunnels.values()}
        port = self.base_local_port
        while port in used_ports or self._is_port_in_use(port):
            port += 1
            if port > self.max_port:
                raise UsbProxyTunnelError("Исчерпан диапазон локальных портов для туннелей")
        return port

    def attach_proxy(self, serial: str, upstream_proxy_url: str) -> int:
        """
        Поднимает локальный шлюз на Mac и пробрасывает его в телефон на 127.0.0.1:1080.
        upstream_proxy_url формат: 'socks5://user:pass@ip:port' или 'http://user:pass@ip:port'
        """
        if not serial or not serial.strip():
            raise UsbProxyTunnelError("Серийный номер устройства не может быть пустым")

        if serial in self.active_tunnels:
            self.detach_proxy(serial)

        local_port = self._get_free_local_port()

        # 1. Запуск форвардера gost (если доступен)
        proc = None
        cmd_gost = [
            self.gost_binary_path,
            "-L", f"socks5://127.0.0.1:{local_port}",
            "-F", upstream_proxy_url,
        ]
        try:
            proc = subprocess.Popen(
                cmd_gost,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                **NO_CONSOLE,
            )
        except (FileNotFoundError, OSError) as exc:
            logger.warning("Не удалось запустить бинарник gost (%s): %s", self.gost_binary_path, exc)

        # 2. Проброс порта через ADB reverse
        adb_cmd = [self.adb_path, "-s", serial, "reverse", "tcp:1080", f"tcp:{local_port}"]
        try:
            result = subprocess.run(
                adb_cmd,
                capture_output=True,
                text=True,
                timeout=5.0,
                check=False,
                **NO_CONSOLE,
            )
            if result.returncode != 0:
                if proc:
                    proc.terminate()
                raise UsbProxyTunnelError(f"Ошибка adb reverse для {serial}: {result.stderr.strip()}")
        except Exception as exc:
            if proc:
                proc.terminate()
            raise UsbProxyTunnelError(f"Сбой выполнения adb reverse: {exc}") from exc

        self.active_tunnels[serial] = {
            "local_port": local_port,
            "process": proc,
            "proxy_url": upstream_proxy_url,
            "verified_ip": None,
        }
        logger.info("Успешно проброшен туннель для %s: 127.0.0.1:1080 -> 127.0.0.1:%d", serial, local_port)
        return local_port

    def detach_proxy(self, serial: str) -> None:
        """Останавливает туннель и удаляет проброс порта при отключении устройства."""
        info = self.active_tunnels.pop(serial, None)
        if not info:
            return

        proc = info.get("process")
        if proc:
            try:
                proc.terminate()
                proc.wait(timeout=1.0)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass

        try:
            subprocess.run(
                [self.adb_path, "-s", serial, "reverse", "--remove", "tcp:1080"],
                capture_output=True,
                timeout=3.0,
                check=False,
                **NO_CONSOLE,
            )
        except Exception as exc:
            logger.debug("Ошибка удаления adb reverse для %s: %s", serial, exc)

    def verify_device_ip(self, serial: str, timeout: float = 8.0) -> Optional[str]:
        """Проверяет внешний IP непосредственно с устройства через проброшенный SOCKS5 (127.0.0.1:1080)."""
        cmd = [
            self.adb_path, "-s", serial, "shell",
            f"curl -s --max-time {int(timeout)} --socks5-hostname 127.0.0.1:1080 https://api.ipify.org || "
            f"curl -s --max-time {int(timeout)} --socks5-hostname 127.0.0.1:1080 https://ifconfig.me/ip",
        ]
        try:
            res = subprocess.run(
                cmd,
                capture_output=True,
                text=True,
                timeout=timeout + 2.0,
                check=False,
                **NO_CONSOLE,
            )
            if res.returncode == 0:
                raw_ip = res.stdout.strip()
                # Валидация IPv4 адреса
                match = re.search(r"\b(?:[0-9]{1,3}\.){3}[0-9]{1,3}\b", raw_ip)
                if match:
                    found_ip = match.group(0)
                    if serial in self.active_tunnels:
                        self.active_tunnels[serial]["verified_ip"] = found_ip
                    return found_ip
        except Exception as exc:
            logger.debug("Ошибка проверки IP на устройстве %s: %s", serial, exc)

        return None

    def detach_all(self) -> None:
        """Останавливает все активные туннели."""
        for serial in list(self.active_tunnels.keys()):
            self.detach_proxy(serial)
