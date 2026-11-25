from __future__ import annotations

import pytest

from desktop.network_gateway import (
    DevicePolicy,
    GatewayError,
    GatewayErrorCode,
    LabGatewayProtocol,
    SimulatedLabGateway,
)


def test_protocol_conformance() -> None:
    gw = SimulatedLabGateway()
    assert isinstance(gw, LabGatewayProtocol)


def test_bind_and_freshness_rejects_stale_ambiguous_and_off_network() -> None:
    gw = SimulatedLabGateway(authorized_network_id="lab-net", identity_ttl=10.0)

    # Успешная привязка
    ident = gw.bind_device("SER-001", "client-a", "lab-net", on_network=True)
    assert ident.serial == "SER-001"
    assert gw.get_identity("SER-001").client_id == "client-a"

    # Устаревшая привязка
    gw.advance_time(11.0)
    with pytest.raises(GatewayError) as exc_stale:
        gw.get_identity("SER-001")
    assert exc_stale.value.code == GatewayErrorCode.STALE_IDENTITY

    # Обновление свежести
    gw.bind_device("SER-001", "client-a", "lab-net", on_network=True)
    assert gw.get_identity("SER-001").client_id == "client-a"

    # Неоднозначная привязка (два client_id на один serial)
    gw.bind_device("SER-001", "client-b", "lab-net", on_network=True)
    with pytest.raises(GatewayError) as exc_amb:
        gw.get_identity("SER-001")
    assert exc_amb.value.code == GatewayErrorCode.AMBIGUOUS_IDENTITY

    # Вне авторизованной сети (другой network_id или on_network=False)
    gw.bind_device("SER-OFF-1", "client-off-1", "guest-wifi", on_network=True)
    with pytest.raises(GatewayError) as exc_off_net:
        gw.get_identity("SER-OFF-1")
    assert exc_off_net.value.code == GatewayErrorCode.OFF_NETWORK

    gw.bind_device("SER-OFF-2", "client-off-2", "lab-net", on_network=False)
    with pytest.raises(GatewayError) as exc_off_flag:
        gw.get_identity("SER-OFF-2")
    assert exc_off_flag.value.code == GatewayErrorCode.OFF_NETWORK


def test_cas_policy_apply_and_restore_scoped_per_device() -> None:
    gw = SimulatedLabGateway(authorized_network_id="lab-net")
    gw.bind_device(
        "DEV-1",
        "c1",
        "lab-net",
        baseline_policy=DevicePolicy(isolated=False, allow_internet=False, allow_lan=True),
    )
    gw.bind_device("DEV-2", "c2", "lab-net")

    p1 = gw.get_policy("DEV-1")
    assert p1.version == 1
    assert p1.isolated is False

    # Конфликт CAS при неверной версии
    with pytest.raises(GatewayError) as exc_cas:
        gw.apply_policy("DEV-1", expected_version=99, isolated=True)
    assert exc_cas.value.code == GatewayErrorCode.CAS_CONFLICT

    # Успешное применение политики для DEV-1
    p2 = gw.apply_policy("DEV-1", expected_version=1, isolated=True, allow_lan=False)
    assert p2.version == 2
    assert p2.isolated is True
    assert p2.allow_lan is False

    # Политика DEV-2 не затронута
    assert gw.get_policy("DEV-2").version == 1
    assert gw.get_policy("DEV-2").isolated is False

    # Восстановление политики DEV-1 через CAS
    with pytest.raises(GatewayError) as exc_restore_cas:
        gw.restore_policy("DEV-1", expected_version=1)
    assert exc_restore_cas.value.code == GatewayErrorCode.CAS_CONFLICT

    restored = gw.restore_policy("DEV-1", expected_version=2)
    assert restored.version == 3
    assert restored.isolated is False
    assert restored.allow_lan is True


def test_counters_generation_reset_and_stale_telemetry() -> None:
    gw = SimulatedLabGateway(authorized_network_id="lab-net", identity_ttl=100.0, telemetry_ttl=5.0)
    gw.bind_device("DEV-T", "ct", "lab-net")

    gw.record_traffic("DEV-T", ip_version=4, transport="tcp", bytes_count=1200)
    gw.record_traffic("DEV-T", ip_version=6, transport="udp", bytes_count=300)

    snap = gw.get_telemetry("DEV-T")
    assert snap.is_stale is False
    assert snap.counters.ipv4_bytes == 1200
    assert snap.counters.ipv6_bytes == 300
    assert snap.counters.tcp_bytes == 1200
    assert snap.counters.udp_bytes == 300
    assert snap.counters.total_bytes == 1500
    assert snap.counters.generation == 1

    # Устаревание телеметрии
    gw.advance_time(6.0)
    with pytest.raises(GatewayError) as exc_stale_tel:
        gw.get_telemetry("DEV-T")
    assert exc_stale_tel.value.code == GatewayErrorCode.STALE_TELEMETRY

    stale_snap = gw.get_telemetry("DEV-T", allow_stale=True)
    assert stale_snap.is_stale is True
    assert stale_snap.counters.total_bytes == 1500

    # Сброс счётчиков увеличивает generation и обновляет отметку времени
    reset = gw.reset_counters("DEV-T")
    assert reset.generation == 2
    assert reset.total_bytes == 0
    assert gw.get_telemetry("DEV-T").is_stale is False


@pytest.mark.parametrize("device_count", [1, 2, 20])
def test_isolation_and_counters_for_1_2_20_devices(device_count: int) -> None:
    gw = SimulatedLabGateway(authorized_network_id="lab-net")
    serials = [f"ANDROID-{i:02d}" for i in range(device_count)]

    for i, serial in enumerate(serials):
        gw.bind_device(serial, f"client-{i:02d}", "lab-net")
        gw.record_traffic(serial, ip_version=4, transport="tcp", bytes_count=100 * (i + 1))

    # Изолируем только первое устройство
    gw.apply_policy(serials[0], expected_version=1, isolated=True)
    gw.record_traffic(serials[0], ip_version=6, transport="udp", bytes_count=999)

    # Счётчики изолированного устройства не изменились
    assert gw.get_telemetry(serials[0]).counters.total_bytes == 100

    # Остальные устройства продолжают учитывать трафик независимо
    for i, serial in enumerate(serials[1:], start=1):
        gw.record_traffic(serial, ip_version=6, transport="udp", bytes_count=50)
        c = gw.get_telemetry(serial).counters
        assert c.ipv4_bytes == 100 * (i + 1)
        assert c.ipv6_bytes == 50
        assert c.total_bytes == 100 * (i + 1) + 50


def test_gateway_client_cannot_control_two_phone_serials() -> None:
    gateway = SimulatedLabGateway()
    gateway.bind_device("phone-1", "client-1", gateway.authorized_network_id)
    gateway.bind_device("phone-2", "client-1", gateway.authorized_network_id)
    for serial in ("phone-1", "phone-2"):
        with pytest.raises(GatewayError) as error:
            gateway.apply_policy(serial, expected_version=1, allow_internet=False)
        assert error.value.code == GatewayErrorCode.AMBIGUOUS_IDENTITY


def test_internet_policy_blocks_both_ip_families_and_preserves_local_traffic() -> None:
    gateway = SimulatedLabGateway()
    gateway.bind_device("phone", "client", gateway.authorized_network_id)
    gateway.apply_policy("phone", expected_version=1, allow_internet=False)
    for family in (4, 6):
        gateway.record_traffic("phone", ip_version=family, transport="udp", bytes_count=80)
    gateway.advance_time(1)
    gateway.record_traffic(
        "phone", ip_version=6, transport="tcp", bytes_count=75, direction="ingress", destination="lan",
    )
    counters = gateway.get_telemetry("phone").counters
    assert (counters.ingress_bytes, counters.ingress_packets, counters.egress_bytes) == (75, 1, 0)
    assert (counters.ipv4_packets, counters.ipv6_packets, counters.udp_bytes) == (0, 1, 0)
    assert counters.window_started_at == 0
    assert counters.last_activity_at == 1
    gateway.restore_policy("phone", expected_version=2)
    gateway.record_traffic("phone", ip_version=4, transport="udp", bytes_count=80)
    assert gateway.get_telemetry("phone").counters.egress_bytes == 80
