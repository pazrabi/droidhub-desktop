"""Read Hub inventory through the native client bundled with macOS Desktop."""

from __future__ import annotations

import json
from pathlib import Path
import sys

from desktop.hub_client import HubClientError, HubDevice
from desktop.macos_hub_transport import ErrorKind, MacOSHubTransport, MacOSHubTransportError


_TRANSPORT_ERRORS = {
    ErrorKind.unavailable: "Помощник Hub недоступен",
    ErrorKind.temporary: "Hub временно недоступен",
    ErrorKind.authorization: "Помощнику нужно разрешение в Связке ключей или новый токен Hub",
    ErrorKind.trust: "Не удалось проверить сертификат Hub",
    ErrorKind.invalid: "Некорректный ответ помощника Hub",
}


class MacOSHubInventory:
    def __init__(self, transport: MacOSHubTransport) -> None:
        self._transport = transport

    def list_devices(self) -> list[HubDevice]:
        try:
            payload = self._transport.list_devices_payload()
        except MacOSHubTransportError as exc:
            raise HubClientError(
                _TRANSPORT_ERRORS[exc.kind],
                retryable=exc.kind in (ErrorKind.unavailable, ErrorKind.temporary),
            ) from None

        try:
            rows = json.loads(payload.decode("utf-8"))
            if isinstance(rows, dict):
                rows = rows.get("devices")
            if not isinstance(rows, list):
                raise ValueError
            return [HubDevice.from_dict(row) for row in rows]
        except (ValueError, TypeError, RecursionError, HubClientError):
            raise HubClientError("Некорректный список устройств Hub") from None


def bundled_inventory() -> MacOSHubInventory | None:
    if sys.platform != "darwin" or not getattr(sys, "frozen", False):
        return None

    bundle = Path(getattr(sys, "_MEIPASS", ""))
    if not bundle.is_absolute():
        raise HubClientError("Не удалось найти комплект помощника Hub")

    assets = bundle / "hub"
    library = assets / "macos_hub_xpc_client.dylib"
    pin = assets / "signing-cert.sha1"
    if not (library.exists() or library.is_symlink() or pin.exists() or pin.is_symlink()):
        return None
    try:
        if not library.is_file() or not pin.is_file():
            raise ValueError
        return MacOSHubInventory(MacOSHubTransport(library, pin.read_text(encoding="ascii").strip()))
    except (OSError, ValueError):
        raise HubClientError("Комплект помощника Hub повреждён") from None
