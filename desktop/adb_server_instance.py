"""Fingerprint the running local ADB listener without starting ADB."""

from __future__ import annotations

from hashlib import sha256
import os
import subprocess
import sys
from time import monotonic


def local_adb_server_instance(timeout: float = 0.5) -> str | None:
    if any(os.environ.get(name) for name in (
        "ADB_SERVER_SOCKET", "ANDROID_ADB_SERVER_ADDRESS", "ANDROID_ADB_SERVER_PORT",
    )):
        return None

    if sys.platform == "win32":
        from desktop.windows_adb_listener import read_windows_listener_instance

        instance = read_windows_listener_instance(5037, timeout)
        if instance is None:
            return None
        pid, started = instance
        return sha256(f"windows:{pid}:{started}".encode("ascii")).hexdigest()
    if sys.platform != "darwin":
        return None

    deadline = monotonic() + timeout
    try:
        output = subprocess.check_output(
            ["/usr/sbin/lsof", "-nP", "-t", "-iTCP:5037", "-sTCP:LISTEN"],
            stderr=subprocess.DEVNULL, text=True, timeout=timeout,
        )
        owners = set(output.split())
        remaining = deadline - monotonic()
        if len(owners) != 1 or remaining <= 0:
            return None
        pid = owners.pop()
        if not pid.isascii() or not pid.isdecimal():
            return None
        started = subprocess.check_output(
            ["/bin/ps", "-p", pid, "-o", "lstart="],
            stderr=subprocess.DEVNULL, text=True, timeout=remaining, env={**os.environ, "LC_ALL": "C", "TZ": "UTC"},
        ).strip()
    except (OSError, subprocess.SubprocessError):
        return None
    return sha256(f"{pid}:{started}".encode("ascii")).hexdigest() if started else None
