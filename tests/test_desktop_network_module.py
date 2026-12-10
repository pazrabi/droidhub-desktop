"""Тесты универсального модуля «Сеть», каскадов, диагностики и pre-flight сценариев."""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
from unittest.mock import MagicMock, patch

import pytest

from desktop.account_warmup import NETWORK_COUNTRY_MISMATCH, STEP_NETWORK_PREFLIGHT, run_account_warmup
from desktop.adb_client import DeviceInfo
from desktop.network_service import (
    NetworkService,
    country_matches,
)
from desktop.network_store import (
    CascadeProfile,
    NetworkStore,
    PhoneExitState,
    PhoneNetworkBinding,
)


def test_country_matches_rules() -> None:
    assert country_matches("NL", "NL") is True
    assert country_matches("nl", "NL") is True
    assert country_matches("DE", "NL") is False
    assert country_matches("NL", "ANY_FOREIGN") is True
    assert country_matches("RU", "ANY_FOREIGN") is False
    assert country_matches("", "ANY_FOREIGN") is False
    assert country_matches("DE", "NL,DE,US") is True
    assert country_matches("FR", "NL,DE,US") is False
    assert country_matches("US", "!RU") is True
    assert country_matches("RU", "!RU") is False
    assert country_matches("RU", "") is True


def test_network_store_cascades_bindings_and_states(tmp_path: Path) -> None:
    store = NetworkStore(tmp_path / "network.sqlite3")

    c1 = store.save_cascade(
        CascadeProfile(
            id="eu-1",
            name="EU Основной",
            protocol="vless_cascade",
            entry_host="bridge.example.com",
            entry_port=443,
            exit_host="exit.example.com",
            exit_port=8443,
            expected_country="NL",
            vless_template="vless://uuid@{entry_host}:{entry_port}#{slot}",
            is_active=True,
        )
    )
    c2 = store.save_cascade(
        CascadeProfile(
            id="us-1",
            name="US Резерв",
            protocol="vless_cascade",
            entry_host="bridge2.example.com",
            entry_port=443,
            exit_host="exit2.example.com",
            exit_port=8443,
            expected_country="US",
            is_active=False,
        )
    )
    assert store.get_active_cascade() == c1

    store.set_active_cascade(c2.id)
    active = store.get_active_cascade()
    assert active is not None
    assert active.id == "us-1"

    binding = store.save_binding(
        PhoneNetworkBinding(
            serial="SER001",
            slot_name="phone-01",
            mode="vless_cascade",
            cascade_id="eu-1",
            expected_country="NL",
        )
    )
    assert store.get_binding("SER001") == binding

    state = store.save_exit_state(
        PhoneExitState(
            serial="SER001",
            exit_ip="198.51.100.10",
            country_code="NL",
            vpn_active=True,
            probe_method="adb_curl:ipinfo",
        )
    )
    assert store.get_exit_state("SER001") == state


def test_preflight_checks_country_and_freshness(tmp_path: Path) -> None:
    store = NetworkStore(tmp_path / "network.sqlite3")
    service = NetworkService(store=store, proxy_db_path=tmp_path / "proxy.sqlite3")

    now = datetime.now(timezone.utc).isoformat(timespec="seconds")
    store.save_exit_state(
        PhoneExitState(
            serial="SER_NL",
            exit_ip="198.51.100.20",
            country_code="NL",
            checked_at=now,
            probe_method="adb_curl:ipinfo",
        )
    )
    store.save_exit_state(
        PhoneExitState(
            serial="SER_RU",
            exit_ip="198.51.100.99",
            country_code="RU",
            checked_at=now,
            probe_method="adb_curl:ipinfo",
        )
    )

    ok_nl = service.check_scenario_network_preflight("SER_NL", "NL")
    assert ok_nl.ok is True
    assert ok_nl.country_code == "NL"

    bad_country = service.check_scenario_network_preflight("SER_NL", "US")
    assert bad_country.ok is False
    assert "US" in bad_country.reason

    bad_ru = service.check_scenario_network_preflight("SER_RU", "ANY_FOREIGN")
    assert bad_ru.ok is False
    assert "RU" in bad_ru.reason

    missing = service.check_scenario_network_preflight("SER_UNKNOWN", "NL")
    assert missing.ok is False


def test_probe_phone_uses_adb_curl_and_saves_state(tmp_path: Path) -> None:
    store = NetworkStore(tmp_path / "network.sqlite3")
    service = NetworkService(store=store, proxy_db_path=tmp_path / "proxy.sqlite3")
    adb = MagicMock()
    adb.adb_path = "/usr/bin/adb"
    adb.list_devices.return_value = [
        DeviceInfo(
            serial="SER01",
            state="device",
            state_display="Онлайн",
            is_network=False,
            connection_type="usb",
            is_ready=True,
            transport_id="7",
            usb_info="1-1",
        ),
    ]

    snap = MagicMock()
    snap.connectivity.vpn = True
    snap.connectivity.internet_status = "validated"
    snap.private_dns_mode = "off"
    snap.wifi_ssid = "LabWiFi"
    inspection = MagicMock(snapshot=snap, message="")

    geo_json = json.dumps({"ip": "203.0.113.55", "country": "DE", "city": "Frankfurt", "org": "AS1234 Test"})
    with (
        patch("desktop.network_service.inspect_android_network", return_value=inspection),
        patch("desktop.network_service._capture_proxy_inventory", return_value=(adb.list_devices(), "adb1")),
        patch("desktop.network_service._check_proxy_server"),
        patch("desktop.network_service._setting", return_value=":0"),
        patch("desktop.network_service._adb_shell", return_value=(0, geo_json)),
    ):
        state = service.probe_phone(adb, "SER01")

    assert state.exit_ip == "203.0.113.55"
    assert state.country_code == "DE"
    assert state.vpn_active is True
    assert state.wifi_ssid == "LabWiFi"
    assert state.route and state.route.application == "unassigned"
    assert store.get_exit_state("SER01") == state


@pytest.mark.parametrize(("observed", "application"), [
    ("proxy.example.com:8080", "matched"),
    ("other.example:8080", "mismatch"),
])
def test_http_check_uses_proxy_observed_on_android(tmp_path: Path, observed: str, application: str) -> None:
    store = NetworkStore(tmp_path / "network.sqlite3")
    store.save_cascade(CascadeProfile(id="entry", name="Proxy", entry_host="proxy.example.com", entry_port=8080))
    store.save_binding(PhoneNetworkBinding(serial="SER01", mode="http_proxy", cascade_id="entry"))
    service = NetworkService(store)
    device = DeviceInfo("SER01", "device", "Онлайн", False, "usb", True, transport_id="7", usb_info="1-1")
    adb = MagicMock()
    adb.list_devices.return_value = [device]
    inspection = MagicMock()
    inspection.snapshot.connectivity.vpn = False
    inspection.snapshot.connectivity.internet_status = "validated"
    inspection.snapshot.private_dns_mode = None
    inspection.snapshot.wifi_ssid = None
    geo = (("203.0.113.55", "DE", "DE", "", ""), "adb_curl:ipinfo")
    with (
        patch("desktop.network_service._capture_proxy_inventory", return_value=([device], "adb1")),
        patch("desktop.network_service._check_proxy_server"),
        patch("desktop.network_service.inspect_android_network", return_value=inspection),
        patch("desktop.network_service._setting", side_effect=lambda _, __, key: observed if key == "http_proxy" else "null"),
        patch("desktop.network_service._probe_geo_on_device", return_value=geo) as probe,
    ):
        state = service.probe_phone(adb, "SER01")

    probe.assert_called_once_with(adb, "7", proxy=observed)
    assert state.route and state.route.application == application
    assert service.check_scenario_network_preflight("SER01", "DE").ok == (application == "matched")


def test_preflight_rejects_old_or_mac_only_evidence(tmp_path: Path) -> None:
    store = NetworkStore(tmp_path / "network.sqlite3")
    service = NetworkService(store)
    now = datetime.now(timezone.utc)
    for method, time in (("proxy_check:ipinfo", now), ("adb_curl:ipinfo", now - timedelta(minutes=10))):
        store.save_exit_state(PhoneExitState(
            serial="SER01", exit_ip="203.0.113.55", country_code="DE",
            checked_at=time.isoformat(), probe_method=method,
        ))
        assert not service.check_scenario_network_preflight("SER01", "DE").ok


def test_account_warmup_preflight_blocks_wrong_country(tmp_path: Path) -> None:
    store = NetworkStore(tmp_path / "network.sqlite3")
    service = NetworkService(store=store, proxy_db_path=tmp_path / "proxy.sqlite3")
    now = datetime.now(timezone.utc).isoformat(timespec="seconds")
    store.save_exit_state(
        PhoneExitState(
            serial="DEV1",
            exit_ip="198.51.100.77",
            country_code="RU",
            checked_at=now,
            probe_method="adb_curl:ipinfo",
        )
    )

    probe = MagicMock()
    probe.adb_path = None
    probe.check_transport.return_value = MagicMock(transport_id="1")

    res = run_account_warmup(
        probe,
        "DEV1",
        mode="single",
        login="user1",
        password="secret",
        required_country="NL",
        network_service=service,
        cancelled=lambda: False,
    )
    assert res["status"] == "failed"
    assert res["step"] == STEP_NETWORK_PREFLIGHT
    assert res["code"] == NETWORK_COUNTRY_MISMATCH
