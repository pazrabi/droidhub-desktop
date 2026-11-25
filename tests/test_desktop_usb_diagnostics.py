import json
from unittest.mock import Mock

import pytest

from desktop.adb_client import AdbClientError, parse_adb_devices_output
from desktop.binaries import BinaryInfo
from desktop.usb_diagnostics import main


@pytest.fixture
def adb(monkeypatch):
    find = Mock(return_value=BinaryInfo("adb", found=True, path="/test/adb"))
    client = Mock()
    monkeypatch.setattr("desktop.usb_diagnostics.find_adb", find)
    monkeypatch.setattr("desktop.usb_diagnostics.AdbClient", client)
    return find, client


def test_report_counts_usb_states_without_identifiers(adb, capsys):
    find, client = adb
    client.return_value.list_devices.return_value = parse_adb_devices_output(
        "List of devices attached\n"
        "READY123 device usb:1-1\n"
        "AUTH123 unauthorized\n"
        "OFFLINE123 offline\n"
        "DUPLICATE123 device usb:1-2\n"
        "DUPLICATE123 offline\n"
        "emulator-5554 offline\n"
        "192.0.2.1:5555 unauthorized\n"
        "UNKNOWN123 device\n"
    )

    assert main(["--adb-path", "/test/adb", "--json"]) == 0
    report = capsys.readouterr().out
    assert json.loads(report) == {
        "status": "ok",
        "ready_count": 1,
        "unauthorized_count": 1,
        "offline_count": 1,
        "ambiguous_count": 2,
    }
    find.assert_called_once_with(custom_path="/test/adb")
    client.assert_called_once_with("/test/adb")


def test_reports_missing_adb_without_starting_client(adb, capsys):
    find, client = adb
    find.return_value = BinaryInfo("adb", found=False, error="private details")
    assert main([]) == 1
    text = capsys.readouterr().out
    assert "ADB не найден" in text
    assert "private details" not in text
    client.assert_not_called()


def test_reports_adb_error_without_raw_details(adb, capsys):
    _, client = adb
    client.return_value.list_devices.side_effect = AdbClientError("private details")
    assert main([]) == 1
    text = capsys.readouterr().out
    assert "Не удалось получить список" in text
    assert "private details" not in text


def test_empty_list_does_not_identify_cable_issue(adb, capsys):
    _, client = adb
    client.return_value.list_devices.return_value = []
    assert main([]) == 0
    assert "Список ADB пуст" in capsys.readouterr().out
