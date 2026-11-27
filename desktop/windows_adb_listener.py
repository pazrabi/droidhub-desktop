"""Find the Windows process behind a localhost TCP listener."""

from __future__ import annotations

import ctypes as ct
from functools import cache
from ipaddress import ip_address
from socket import ntohs
from time import monotonic

_DWORD = ct.c_uint32
_AF_INET = 2
_AF_INET6 = 23
_TCP_TABLE_OWNER_PID_LISTENER = 3
_ERROR_INSUFFICIENT_BUFFER = 122
_ERROR_NOT_SUPPORTED = 50
_PROCESS_QUERY_LIMITED_INFORMATION = 0x1000


class _Tcp4Row(ct.Structure):
    _fields_ = [
        ("state", _DWORD), ("local_address", ct.c_ubyte * 4), ("local_port", _DWORD),
        ("remote_address", ct.c_ubyte * 4), ("remote_port", _DWORD), ("pid", _DWORD),
    ]


class _Tcp6Row(ct.Structure):
    _fields_ = [
        ("local_address", ct.c_ubyte * 16), ("local_scope", _DWORD), ("local_port", _DWORD),
        ("remote_address", ct.c_ubyte * 16), ("remote_scope", _DWORD), ("remote_port", _DWORD),
        ("state", _DWORD), ("pid", _DWORD),
    ]


class _FileTime(ct.Structure):
    _fields_ = [("low", _DWORD), ("high", _DWORD)]


@cache
def _windows_functions():
    iphlpapi = ct.WinDLL("iphlpapi.dll")
    kernel32 = ct.WinDLL("kernel32.dll")
    tcp_table = iphlpapi.GetExtendedTcpTable
    tcp_table.argtypes = (ct.c_void_p, ct.POINTER(_DWORD), ct.c_int, _DWORD, ct.c_int, _DWORD)
    tcp_table.restype = _DWORD
    open_process = kernel32.OpenProcess
    open_process.argtypes = (_DWORD, ct.c_int, _DWORD)
    open_process.restype = ct.c_void_p
    process_times = kernel32.GetProcessTimes
    process_times.argtypes = (ct.c_void_p,) + (ct.POINTER(_FileTime),) * 4
    process_times.restype = ct.c_int
    close_handle = kernel32.CloseHandle
    close_handle.argtypes = (ct.c_void_p,)
    close_handle.restype = ct.c_int
    return tcp_table, open_process, process_times, close_handle


def _listener_pids(tcp_table, family: int, port: int, deadline: float) -> set[int]:
    size = _DWORD()
    buffer = None
    for _ in range(4):
        if monotonic() >= deadline:
            raise TimeoutError
        code = tcp_table(buffer, ct.byref(size), 0, family, _TCP_TABLE_OWNER_PID_LISTENER, 0)
        if code == 0 and buffer is not None:
            break
        if code == _ERROR_NOT_SUPPORTED and family == _AF_INET6:
            return set()
        if code != _ERROR_INSUFFICIENT_BUFFER or size.value < ct.sizeof(_DWORD):
            raise OSError(f"GetExtendedTcpTable returned {code}")
        buffer = ct.create_string_buffer(size.value)
    else:
        raise OSError("Windows TCP listener table kept changing")

    row = _Tcp4Row if family == _AF_INET else _Tcp6Row
    offset = ct.sizeof(_DWORD)
    count = _DWORD.from_buffer(buffer).value
    if offset + count * ct.sizeof(row) > len(buffer):
        raise OSError("Invalid Windows TCP listener table")

    owners = set()
    for index in range(count):
        entry = row.from_buffer(buffer, offset + index * ct.sizeof(row))
        if not entry.pid or ntohs(entry.local_port & 0xFFFF) != port:
            continue
        address = ip_address(bytes(entry.local_address))
        mapped = getattr(address, "ipv4_mapped", None)
        if address.is_unspecified or address.is_loopback or (mapped is not None and mapped.is_loopback):
            owners.add(entry.pid)
    return owners


def read_windows_listener_instance(port: int, timeout: float) -> tuple[int, int] | None:
    deadline = monotonic() + timeout
    try:
        tcp_table, open_process, process_times, close_handle = _windows_functions()
        owners = _listener_pids(tcp_table, _AF_INET, port, deadline) | _listener_pids(
            tcp_table, _AF_INET6, port, deadline,
        )
        if len(owners) != 1 or monotonic() >= deadline:
            return None
        pid = owners.pop()
        handle = open_process(_PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
        if not handle:
            return None
        try:
            created, exited, kernel, user = (_FileTime() for _ in range(4))
            if not process_times(handle, ct.byref(created), ct.byref(exited), ct.byref(kernel), ct.byref(user)):
                return None
            started = (created.high << 32) | created.low
            return (pid, started) if started and monotonic() < deadline else None
        finally:
            close_handle(handle)
    except OSError:
        return None
