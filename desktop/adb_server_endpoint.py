"""Resolve the supported local endpoints of the ADB client."""

from __future__ import annotations

from ipaddress import ip_address
import os
import re


def local_adb_tcp_endpoint() -> tuple[str, int] | None:
    # ADB_SERVER_SOCKET takes precedence even when it is empty or unsupported.
    spec = os.environ.get("ADB_SERVER_SOCKET")
    if spec is not None:
        if not spec.startswith("tcp:"):
            return None
        address, separator, port = spec[4:].rpartition(":")
        if not separator:
            address = "localhost"
    else:
        address = os.environ.get("ANDROID_ADB_SERVER_ADDRESS", "localhost")
        port = os.environ.get("ANDROID_ADB_SERVER_PORT") or "5037"

    if not re.fullmatch(r"[1-9][0-9]{0,4}", port) or int(port) > 65535:
        return None
    if address == "localhost":
        return "127.0.0.1", int(port)
    if address.startswith("[") and address.endswith("]"):
        address = address[1:-1]
        if ":" not in address:
            return None
    elif ":" in address:
        # ADB requires brackets to disambiguate an IPv6 literal and a port.
        return None

    try:
        host = ip_address(address)
    except ValueError:
        return None
    if not host.is_loopback or "%" in address:
        return None
    return str(host), int(port)


def local_adb_unix_socket_path() -> str | None:
    spec = os.environ.get("ADB_SERVER_SOCKET", "")
    kind, _, path = spec.partition(":")
    if kind in {"local", "localfilesystem"} and path.startswith("/"):
        return path
    return None
