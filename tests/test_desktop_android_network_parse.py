"""Тесты чистых ограниченных парсеров сетевой диагностики Android."""

from __future__ import annotations

from dataclasses import FrozenInstanceError

import pytest

from desktop.android_network_parse import (
    MAX_INPUT_CHARS, MAX_SSID_LEN, ConnectivityReading, parse_connectivity, parse_wifi_status,
)


def test_connectivity_reading_is_frozen() -> None:
    reading = ConnectivityReading(
        default_transport="WIFI",
        vpn=False,
        dns_servers=("192.0.2.53",),
        private_dns_active=None,
    )
    with pytest.raises(FrozenInstanceError):
        reading.vpn = True  # type: ignore[misc]


def test_parse_connectivity_standard_aosp_wifi() -> None:
    text = (
        "Active default network: 100\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{100}  handle{432902426637}  "
        "ni{WIFI[] - CONNECTED/CONNECTED}  "
        "lp{{InterfaceName: wlan0 LinkAddresses: [ 192.0.2.10/24 ] "
        "DnsAddresses: [ /192.0.2.53, /2001:0db8:0000:0000:0000:0000:0000:0001 ] "
        "MTU: 1500}}  "
        "nc{[ Transports: WIFI Capabilities: INTERNET&NOT_VPN&VALIDATED ]}  "
        "Score(70)}\n"
        "  NetworkAgentInfo{network{101}  handle{437197393933}  "
        "lp{{InterfaceName: rmnet0 DnsAddresses: [ /10.0.0.1 ]}}  "
        "nc{[ Transports: CELLULAR Capabilities: INTERNET&NOT_VPN ]}}\n"
        "NetworkRequests:\n"
        "  NetworkRequest [ REQUEST id=1, [ Transports: VPN ] ]\n"
    )
    reading = parse_connectivity(text)
    assert reading == ConnectivityReading(
        default_transport="WIFI",
        vpn=False,
        dns_servers=("192.0.2.53", "2001:db8::1"),
        internet_status="validated",
        private_dns_active=None,
    )


def test_parse_connectivity_newer_bracket_id_format() -> None:
    text = (
        "Active default network: 105\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{[ETHERNET CONNECTED/CONNECTED - 105] "
        "lp{{InterfaceName: eth0 DnsAddresses: [ /198.51.100.2 ]}} "
        "nc{[ Transports: ETHERNET Capabilities: INTERNET&NOT_VPN&CAPTIVE_PORTAL ]}}\n"
        "Status for known UIDs:\n"
    )
    reading = parse_connectivity(text)
    assert reading == ConnectivityReading(
        default_transport="ETHERNET",
        vpn=False,
        dns_servers=("198.51.100.2",),
        internet_status="captive_portal",
        private_dns_active=None,
    )


def test_parse_connectivity_vpn_observed_non_default_and_default() -> None:
    non_default_vpn = (
        "Active default network: 100\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{100} lp{{InterfaceName: wlan0 DnsAddresses: [ /192.0.2.53 ]}} "
        "nc{[ Transports: WIFI Capabilities: INTERNET&NOT_VPN ]}}\n"
        "  NetworkAgentInfo{network{102} lp{{InterfaceName: tun0 DnsAddresses: [ /10.8.0.1 ]}} "
        "nc{[ Transports: VPN Capabilities: INTERNET ]}}\n"
    )
    assert parse_connectivity(non_default_vpn) == ConnectivityReading(
        default_transport="WIFI",
        vpn=True,
        dns_servers=("192.0.2.53",),
        internet_status="not_validated",
        private_dns_active=None,
    )

    default_vpn = (
        "Active default network: 102\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{102} lp{{InterfaceName: tun0 DnsAddresses: [ /10.8.0.1 ] "
        "UsePrivateDns: true}} nc{[ Transports: CELLULAR|VPN Capabilities: INTERNET ]}}\n"
    )
    assert parse_connectivity(default_vpn) == ConnectivityReading(
        default_transport="VPN",
        vpn=True,
        dns_servers=("10.8.0.1",),
        internet_status="not_validated",
        private_dns_active=True,
    )


def test_parse_connectivity_none_and_empty_dns_distinct() -> None:
    none_text = (
        "Active default network: none\n"
        "Current Networks:\n"
        "NetworkRequests:\n"
    )
    assert parse_connectivity(none_text) == ConnectivityReading(
        default_transport="NONE",
        vpn=False,
        dns_servers=None,
        private_dns_active=None,
    )

    empty_dns_text = (
        "Active default network: 200\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{200} lp{{InterfaceName: bt-pan DnsAddresses: [] "
        "UsePrivateDns: false}} nc{[ Transports: BLUETOOTH Capabilities: INTERNET&NOT_VPN ]}}\n"
        "Status for known UIDs:\n"
    )
    assert parse_connectivity(empty_dns_text) == ConnectivityReading(
        default_transport="BLUETOOTH",
        vpn=False,
        dns_servers=(),
        internet_status="not_validated",
        private_dns_active=False,
    )


def test_parse_connectivity_requires_explicit_private_dns_status() -> None:
    strict_text = (
        "Active default network: 100\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{100} lp{{DnsAddresses: [ /8.8.8.8 ] "
        "PrivateDnsServerName: dns.google}} nc{[ Transports: CELLULAR ]}}\n"
    )
    assert parse_connectivity(strict_text).private_dns_active is None

    explicit_text = (
        "Active default network: 100\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{100} lp{{DnsAddresses: [ /8.8.8.8 ] "
        "UsePrivateDns: false PrivateDnsServerName: dns.google}} nc{[ Transports: CELLULAR ]}}\n"
    )
    assert parse_connectivity(explicit_text).private_dns_active is False


def test_parse_connectivity_ignores_status_history_requests() -> None:
    text = (
        "Active default network: 100\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{100} lp{{DnsAddresses: [ /192.0.2.53 ]}} "
        "nc{[ Transports: WIFI ]}}\n"
        "Status:\n"
        "  NetworkAgentInfo{network{500} lp{{DnsAddresses: [ /10.9.9.9 ]}} "
        "nc{[ Transports: VPN ]}}\n"
        "History:\n"
        "  NetworkAgentInfo{network{501} nc{[ Transports: VPN ]}}\n"
        "NetworkRequests:\n"
        "  NetworkAgentInfo{network{502} nc{[ Transports: VPN ]}}\n"
    )
    reading = parse_connectivity(text)
    assert reading == ConnectivityReading(
        default_transport="WIFI",
        vpn=False,
        dns_servers=("192.0.2.53",),
        private_dns_active=None,
    )


def test_parse_connectivity_unsupported_and_truncated_cases() -> None:
    # Неизвестная строка в Current Networks делает vpn=None при отсутствии VPN.
    unknown_row = (
        "Active default network: 100\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{100} lp{{DnsAddresses: [ /192.0.2.53 ]}} "
        "nc{[ Transports: WIFI ]}}\n"
        "  UnsupportedAgentFormat id=101 transport=VPN\n"
        "Status for known UIDs:\n"
    )
    assert parse_connectivity(unknown_row) == ConnectivityReading(
        default_transport="WIFI",
        vpn=None,
        dns_servers=("192.0.2.53",),
        private_dns_active=None,
    )

    # Обрезанная строка NetworkAgentInfo без закрывающей скобки.
    truncated = (
        "Active default network: 100\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{100} lp{{DnsAddresses: [ /192.0.2.53 ]}} nc{[ Transports: WIFI\n"
    )
    assert parse_connectivity(truncated) == ConnectivityReading()

    # Невалидный DNS IP-адрес не проходит нормализацию.
    bad_dns = (
        "Active default network: 100\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{100} lp{{DnsAddresses: [ /999.999.1.1 ]}} "
        "nc{[ Transports: WIFI ]}}\n"
        "Status for known UIDs:\n"
    )
    assert parse_connectivity(bad_dns) == ConnectivityReading(
        default_transport="WIFI",
        vpn=False,
        dns_servers=None,
        private_dns_active=None,
    )

    # Неизвестный транспорт не попадает в default_transport.
    unknown_transport = (
        "Active default network: 100\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{100} lp{{DnsAddresses: []}} "
        "nc{[ Transports: SATELLITE ]}}\n"
        "Status for known UIDs:\n"
    )
    assert parse_connectivity(unknown_transport) == ConnectivityReading(
        default_transport=None,
        vpn=False,
        dns_servers=(),
        private_dns_active=None,
    )

    assert parse_connectivity("") == ConnectivityReading()
    assert parse_connectivity("x" * (MAX_INPUT_CHARS + 1)) == ConnectivityReading()


def test_parse_wifi_status_basic_and_sensitive_filtering() -> None:
    connected = (
        'Wifi is connected to "Office 5G"\n'
        'WifiInfo: SSID: "Office 5G", BSSID: aa:bb:cc:dd:ee:ff, '
        'Passphrase: "secret-key", Security: WPA2\n'
    )
    assert parse_wifi_status(connected) == (True, "Office 5G")
    assert parse_wifi_status("Wifi is not connected\n") == (False, None)
    assert parse_wifi_status("Wifi is disabled\n") == (False, None)


def test_parse_wifi_status_redacted_ambiguous_and_bounded() -> None:
    assert parse_wifi_status('Wifi is connected to "<unknown ssid>"\n') == (True, None)
    assert parse_wifi_status('Wifi is connected to "<redacted>"\n') == (True, None)
    assert parse_wifi_status('Wifi is connected to ""\n') == (True, None)

    # Неоднозначность нескольких подключений.
    multi = (
        'Wifi is connected to "PrimaryNet"\n'
        'Wifi is connected to "SecondaryNet"\n'
    )
    assert parse_wifi_status(multi) == (True, None)

    # Противоречивые состояния.
    conflict = (
        'Wifi is connected to "PrimaryNet"\n'
        "Wifi is not connected\n"
    )
    assert parse_wifi_status(conflict) == (None, None)

    # Непечатные символы и превышение длины SSID.
    assert parse_wifi_status('Wifi is connected to "bad\x00ssid"\n') == (True, None)
    long_ssid = "A" * (MAX_SSID_LEN + 1)
    assert parse_wifi_status(f'Wifi is connected to "{long_ssid}"\n') == (True, None)

    assert parse_wifi_status("unrecognized output") == (None, None)
    assert parse_wifi_status("") == (None, None)


def test_current_network_requests_do_not_appear_as_vpn_and_scoped_dns_survives():
    text = (
        "Active default network: 100\n"
        "Current Networks:\n"
        "  NetworkAgentInfo{network{100} lp{{DnsAddresses: [ /fe80::1%wlan0, /192.0.2.53 ]}} "
        "nc{[ Transports: WIFI ]}}\n"
        "    Requests:\n"
        "      NetworkRequest [ REQUEST id=1, [ Transports: VPN ] ]\n"
        "    Inactivity Timers:\n"
        "Status for known UIDs:\n"
    )
    assert parse_connectivity(text) == ConnectivityReading(
        default_transport="WIFI", vpn=False, dns_servers=("fe80::1%wlan0", "192.0.2.53"),
    )
    assert parse_connectivity(text.split("Status for known UIDs:")[0]).vpn is None


def test_unquoted_redacted_ssid_still_reports_connected():
    assert parse_wifi_status("Wifi is connected to <unknown ssid>") == (True, None)
