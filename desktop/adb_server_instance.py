"""Fingerprint the running local ADB listener without starting ADB."""

from __future__ import annotations

from hashlib import sha256
import os
import socket
import stat
import struct
import subprocess
import sys
from time import monotonic

from desktop.adb_server_endpoint import local_adb_tcp_endpoint, local_adb_unix_socket_path
from desktop.process_flags import NO_CONSOLE

# Darwin sys/un.h. Python does not expose these on all macOS builds.
_SOL_LOCAL = 0
_LOCAL_PEERPID = 2


def _macos_listener_pids(output: str, host: str, port: int) -> set[str]:
    ipv6 = ":" in host
    address = f"[{host}]" if ipv6 else host
    matching_type = "IPv6" if ipv6 else "IPv4"
    matching_names = {f"{address}:{port}", f"*:{port}"}
    pid = file_type = ""
    owners = set()
    for line in output.splitlines():
        field, value = line[:1], line[1:]
        if field == "p":
            pid, file_type = value, ""
        elif field == "f":
            file_type = ""
        elif field == "t":
            file_type = value
        elif field == "n" and file_type == matching_type and value in matching_names:
            if pid.isascii() and pid.isdecimal():
                owners.add(pid)
    return owners


def _macos_process_started(pid: str, deadline: float) -> str:
    remaining = deadline - monotonic()
    if remaining <= 0:
        return ""
    return subprocess.check_output(
        ["/bin/ps", "-p", pid, "-o", "lstart="],
        stderr=subprocess.DEVNULL, text=True, timeout=remaining, env={**os.environ, "LC_ALL": "C", "TZ": "UTC"},
        **NO_CONSOLE,
    ).strip()


def _macos_unix_instance(path: str, timeout: float) -> str | None:
    deadline = monotonic() + timeout
    try:
        before = os.stat(path)
        remaining = deadline - monotonic()
        if not stat.S_ISSOCK(before.st_mode) or remaining <= 0:
            return None
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
            connection.settimeout(remaining)
            connection.connect(path)
            peer_pid = connection.getsockopt(_SOL_LOCAL, _LOCAL_PEERPID, struct.calcsize("=i"))
            (pid,) = struct.unpack("=i", peer_pid)
            if pid <= 0:
                return None
            started = _macos_process_started(str(pid), deadline)
            after = os.stat(path)
    except (OSError, subprocess.SubprocessError):
        return None
    node = (before.st_dev, before.st_ino)
    if not started or node != (after.st_dev, after.st_ino):
        return None
    return sha256(f"unix:{pid}:{started}:{node[0]}:{node[1]}:".encode("ascii") + os.fsencode(path)).hexdigest()


def local_adb_server_instance(timeout: float = 0.5) -> str | None:
    endpoint = local_adb_tcp_endpoint()
    if endpoint is None:
        if sys.platform == "darwin" and (path := local_adb_unix_socket_path()) is not None:
            return _macos_unix_instance(path, timeout)
        return None
    host, port = endpoint
    # Preserve tokens already saved by earlier Desktop versions for default ADB.
    suffix = "" if endpoint == ("127.0.0.1", 5037) else f":{host}:{port}"
    if sys.platform == "win32":
        from desktop.windows_adb_listener import read_windows_listener_instance

        instance = read_windows_listener_instance(host, port, timeout)
        if instance is None:
            return None
        pid, started = instance
        return sha256(f"windows:{pid}:{started}{suffix}".encode("ascii")).hexdigest()
    if sys.platform != "darwin":
        return None

    deadline = monotonic() + timeout
    try:
        output = subprocess.check_output(
            ["/usr/sbin/lsof", "-nP", "-Fpftn", f"-iTCP:{port}", "-sTCP:LISTEN"],
            stderr=subprocess.DEVNULL, text=True, timeout=timeout, **NO_CONSOLE,
        )
        owners = _macos_listener_pids(output, host, port)
        if len(owners) != 1:
            return None
        pid = owners.pop()
        started = _macos_process_started(pid, deadline)
    except (OSError, subprocess.SubprocessError):
        return None
    return sha256(f"{pid}:{started}{suffix}".encode("ascii")).hexdigest() if started else None
