from pathlib import Path
from threading import Event
from unittest.mock import Mock, call

import pytest

from desktop.adb_client import AdbClient, AdbClientError, DeviceInfo
from desktop.device_links import DeviceLinkError, LinkRegistry
from desktop.usb_bridge import (
    STATUS_ADB_ERROR,
    STATUS_AUTH_ERROR,
    STATUS_CONFLICT_ERROR,
    STATUS_GENERIC_ERROR,
    STATUS_NETWORK_ERROR,
    STATUS_NOT_FOUND_ERROR,
    STATUS_REGISTRY_ERROR,
    publish_presence,
)
from desktop.usb_presence_client import (
    USBPresenceAuthError,
    USBPresenceClient,
    USBPresenceClientError,
    USBPresenceConflictError,
    USBPresenceNetworkError,
    USBPresenceNotFoundError,
)


def test_publisher_clears_stale_session_and_reads_registry_again(tmp_path: Path) -> None:
    registry = LinkRegistry(tmp_path / "links.json")
    registry.link("usb-phone", "redmi")
    phone = DeviceInfo(
        serial="usb-phone", state="device", state_display="Готов", is_network=False,
        connection_type="USB", is_ready=True, usb_info="usb:1-2",
    )
    adb = Mock(spec=AdbClient)
    adb.list_devices.side_effect = [[phone], AdbClientError("ADB не отвечает"), [phone]]
    client = Mock(spec=USBPresenceClient)
    client.open_session.side_effect = ["first", "second"]
    stop = Mock(spec=Event)
    stop.is_set.side_effect = lambda: stop.wait.call_count == 3

    def update_links_on_second_wait(_interval: float) -> None:
        if stop.wait.call_count == 2:
            LinkRegistry(registry.path).unlink(serial=phone.serial)

    stop.wait.side_effect = update_links_on_second_wait
    publish_presence(client, adb, registry, stop, notify=Mock())

    assert client.mock_calls == [
        call.open_session(), call.publish_snapshot("first", ("redmi",)),
        call.close_session("first"), call.open_session(), call.publish_snapshot("second", ()),
        call.close_session("second"),
    ]


def test_publish_presence_diagnostics_recovery_and_deduplication(tmp_path: Path) -> None:
    """Тест fake-loop без синхронизации: повтор сетевой ошибки, конфликт, повторное открытие и дедупликация."""
    registry = LinkRegistry(tmp_path / "links.json")
    registry.link("usb-phone", "hub-phone-1")
    phone = DeviceInfo(
        serial="usb-phone", state="device", state_display="Готов", is_network=False,
        connection_type="USB", is_ready=True, usb_info="usb:1-2",
    )
    adb = Mock(spec=AdbClient)
    adb.list_devices.return_value = [phone]

    client = Mock(spec=USBPresenceClient)
    client.open_session.side_effect = [
        USBPresenceNetworkError("Connection refused to https://secret-hub.internal/api"),
        USBPresenceNetworkError("Timeout connecting to server"),
        "session-conflict",
        "session-recovered",
    ]
    client.publish_snapshot.side_effect = [
        USBPresenceConflictError("Session 409 conflict: expired"),
        None,
        None,
    ]

    stop = Mock(spec=Event)
    stop.is_set.side_effect = lambda: stop.wait.call_count >= 5

    notifications: list[str] = []
    publish_presence(client, adb, registry, stop, notify=notifications.append)

    # 1. Проверяем точный список уведомлений и отсутствие дубликатов
    assert notifications == [
        STATUS_NETWORK_ERROR,
        STATUS_CONFLICT_ERROR,
        "USB-устройств передано: 1",
    ]

    # 2. Проверяем, что в уведомления не утекли URL, токены или сырые ошибки
    for msg in notifications:
        assert "secret-hub" not in msg
        assert "https://" not in msg
        assert "Connection refused" not in msg
        assert "Session 409 conflict" not in msg
        assert "usb-phone" not in msg

    # 3. Проверяем полный порядок вызовов сессий:
    # 2 сетевые ошибки -> открытие конфликтной сессии -> конфликт на отправке -> закрытие сессии ->
    # повторное открытие новой сессии -> 2 успешные публикации -> закрытие recovered сессии в finally
    assert client.mock_calls == [
        call.open_session(),
        call.open_session(),
        call.open_session(),
        call.publish_snapshot("session-conflict", ("hub-phone-1",)),
        call.close_session("session-conflict"),
        call.open_session(),
        call.publish_snapshot("session-recovered", ("hub-phone-1",)),
        call.publish_snapshot("session-recovered", ("hub-phone-1",)),
        call.close_session("session-recovered"),
    ]


def test_publish_presence_splits_registry_and_adb_errors() -> None:
    """Разделение диагностики: ошибка реестра привязок отделена от ошибки ADB."""
    registry = Mock(spec=LinkRegistry)
    registry.load.side_effect = [DeviceLinkError("Corrupted file"), None]

    adb = Mock(spec=AdbClient)
    adb.list_devices.side_effect = [AdbClientError("ADB daemon not running")]

    client = Mock(spec=USBPresenceClient)
    stop = Mock(spec=Event)
    stop.is_set.side_effect = lambda: stop.wait.call_count >= 2

    notifications: list[str] = []
    publish_presence(client, adb, registry, stop, notify=notifications.append)

    assert notifications == [
        STATUS_REGISTRY_ERROR,
        STATUS_ADB_ERROR,
    ]
    # При ошибках чтения реестра или списка ADB снимки не отправляются
    assert client.open_session.call_count == 0
    assert client.publish_snapshot.call_count == 0


@pytest.mark.parametrize(
    ("error_factory", "expected_status"),
    [
        (lambda: USBPresenceAuthError("401 Unauthorized token secret-token-xyz"), STATUS_AUTH_ERROR),
        (lambda: USBPresenceNotFoundError("404 USB endpoint not found"), STATUS_NOT_FOUND_ERROR),
        (lambda: USBPresenceClientError("500 Internal error"), STATUS_GENERIC_ERROR),
    ],
)
def test_publish_presence_typed_errors_emit_fixed_strings(
    tmp_path: Path, error_factory, expected_status: str,
) -> None:
    """Диагностика типизированных ошибок клиента (401/404/generic) формирует фиксированные локализованные строки."""
    registry = LinkRegistry(tmp_path / "links.json")
    registry.link("usb-phone", "hub-phone-1")
    phone = DeviceInfo(
        serial="usb-phone", state="device", state_display="Готов", is_network=False,
        connection_type="USB", is_ready=True, usb_info="usb:1-2",
    )
    adb = Mock(spec=AdbClient)
    adb.list_devices.return_value = [phone]

    client = Mock(spec=USBPresenceClient)
    client.open_session.side_effect = error_factory()

    stop = Mock(spec=Event)
    stop.is_set.side_effect = lambda: stop.wait.call_count >= 1

    notifications: list[str] = []
    publish_presence(client, adb, registry, stop, notify=notifications.append)

    assert notifications == [expected_status]
    for msg in notifications:
        assert "secret-token-xyz" not in msg
        assert "500" not in msg
        assert "usb-phone" not in msg
