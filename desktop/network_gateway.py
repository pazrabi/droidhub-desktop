"""Контракт и программный стенд выделенного шлюза DroidHub."""

from __future__ import annotations

from dataclasses import dataclass, replace
from math import isfinite
from enum import Enum
from typing import Callable, Protocol, runtime_checkable


class GatewayErrorCode(str, Enum):
    """Коды ошибок изолированного лабораторного Wi-Fi шлюза."""

    NOT_FOUND = "not_found"
    STALE_IDENTITY = "stale_identity"
    AMBIGUOUS_IDENTITY = "ambiguous_identity"
    OFF_NETWORK = "off_network"
    CAS_CONFLICT = "cas_conflict"
    STALE_TELEMETRY = "stale_telemetry"
    INVALID_ARGUMENT = "invalid_argument"


class GatewayError(Exception):
    """Базовое исключение протокола и симулятора лабораторного шлюза."""

    def __init__(self, code: GatewayErrorCode, message: str) -> None:
        self.code = code
        self.message = message
        super().__init__(f"[{code.value}] {message}")


@dataclass(frozen=True)
class DeviceIdentity:
    """Стабильная привязка локального Android serial к клиенту шлюза."""

    serial: str
    client_id: str
    network_id: str
    on_network: bool
    last_seen_at: float


@dataclass(frozen=True)
class DevicePolicy:
    """Политика доступа устройства в изолированной лабораторной сети."""

    isolated: bool = False
    allow_internet: bool = True
    allow_lan: bool = True
    version: int = 1


@dataclass(frozen=True)
class TrafficCounters:
    """Счётчики трафика клиента по протоколам и поколениям сброса."""

    ipv4_bytes: int = 0
    ipv6_bytes: int = 0
    tcp_bytes: int = 0
    udp_bytes: int = 0
    ingress_bytes: int = 0
    egress_bytes: int = 0
    ingress_packets: int = 0
    egress_packets: int = 0
    ipv4_packets: int = 0
    ipv6_packets: int = 0
    generation: int = 1
    window_started_at: float = 0.0
    last_activity_at: float | None = None
    telemetry_at: float = 0.0

    @property
    def total_bytes(self) -> int:
        return self.ipv4_bytes + self.ipv6_bytes


@dataclass(frozen=True)
class TelemetrySnapshot:
    """Снимок телеметрии клиента с признаком устаревания."""

    serial: str
    client_id: str
    counters: TrafficCounters
    is_stale: bool


@dataclass(frozen=True)
class GatewayEvent:
    """Моделируемое событие шлюза для детерминированного аудита."""

    timestamp: float
    kind: str
    serial: str
    detail: str


@runtime_checkable
class LabGatewayProtocol(Protocol):
    """Типизированный интерфейс для будущего аппаратного лабораторного Wi-Fi шлюза."""

    def bind_device(
        self,
        serial: str,
        client_id: str,
        network_id: str,
        *,
        on_network: bool = True,
    ) -> DeviceIdentity:
        """Привязать локальный Android serial к стабильному клиенту шлюза."""
        ...

    def get_identity(self, serial: str) -> DeviceIdentity:
        """Получить актуальную привязку устройства; отклонить устаревшую/неоднозначную/вне сети."""
        ...

    def get_policy(self, serial: str) -> DevicePolicy:
        """Получить текущую политику устройства."""
        ...

    def apply_policy(
        self,
        serial: str,
        expected_version: int,
        *,
        isolated: bool | None = None,
        allow_internet: bool | None = None,
        allow_lan: bool | None = None,
    ) -> DevicePolicy:
        """Применить политику устройства через compare-and-swap (CAS)."""
        ...

    def restore_policy(self, serial: str, expected_version: int) -> DevicePolicy:
        """Восстановить базовую политику устройства через compare-and-swap (CAS)."""
        ...

    def get_telemetry(self, serial: str, *, allow_stale: bool = False) -> TelemetrySnapshot:
        """Получить счётчики трафика устройства; при allow_stale=False отклонять устаревшие данные."""
        ...

    def reset_counters(self, serial: str) -> TrafficCounters:
        """Сбросить счётчики устройства и увеличить поколение (generation)."""
        ...


@dataclass
class _DeviceState:
    """Внутреннее состояние одного устройства в симуляторе."""

    identity: DeviceIdentity
    policy: DevicePolicy
    baseline_policy: DevicePolicy
    counters: TrafficCounters
    awaiting_fresh_evidence: bool = False


class SimulatedLabGateway:
    """Детерминированный in-memory симулятор авторизованного лабораторного Wi-Fi шлюза."""

    def __init__(
        self,
        *,
        authorized_network_id: str = "lab-wifi-isolated",
        identity_ttl: float = 30.0,
        telemetry_ttl: float = 15.0,
        clock: Callable[[], float] | None = None,
    ) -> None:
        if (
            not authorized_network_id.strip()
            or not isfinite(identity_ttl) or identity_ttl <= 0
            or not isfinite(telemetry_ttl) or telemetry_ttl <= 0
        ):
            raise GatewayError(GatewayErrorCode.INVALID_ARGUMENT, "Некорректные параметры сети.")
        self.authorized_network_id = authorized_network_id
        self.identity_ttl = identity_ttl
        self.telemetry_ttl = telemetry_ttl
        self._now: float = 0.0
        self._clock = clock
        self._devices: dict[str, list[_DeviceState]] = {}
        self._events: list[GatewayEvent] = []

    def now(self) -> float:
        """Текущее время симулятора."""
        return self._clock() if self._clock is not None else self._now

    def advance_time(self, seconds: float) -> float:
        """Продвинуть внутренние часы симулятора на заданное число секунд."""
        if self._clock is not None or not isfinite(seconds) or seconds < 0:
            raise GatewayError(
                GatewayErrorCode.INVALID_ARGUMENT,
                "Сдвиг доступен только для внутренних часов и требует конечного неотрицательного числа.",
            )
        self._now += seconds
        return self._now

    @property
    def events(self) -> tuple[GatewayEvent, ...]:
        """История моделируемых событий шлюза."""
        return tuple(self._events)

    def _emit(self, kind: str, serial: str, detail: str) -> None:
        self._events.append(
            GatewayEvent(timestamp=self.now(), kind=kind, serial=serial, detail=detail)
        )

    def bind_device(
        self,
        serial: str,
        client_id: str,
        network_id: str,
        *,
        on_network: bool = True,
        baseline_policy: DevicePolicy | None = None,
    ) -> DeviceIdentity:
        """Привязать serial к client_id; повторная привязка того же client_id обновляет свежесть."""
        if not all(value and value == value.strip() for value in (serial, client_id, network_id)):
            raise GatewayError(
                GatewayErrorCode.INVALID_ARGUMENT,
                "Параметры serial, client_id и network_id должны быть непустыми.",
            )

        ts = self.now()
        identity = DeviceIdentity(
            serial=serial,
            client_id=client_id,
            network_id=network_id,
            on_network=on_network,
            last_seen_at=ts,
        )
        entries = self._devices.setdefault(serial, [])
        for idx, state in enumerate(entries):
            if state.identity.client_id == client_id:
                network_changed = state.identity.network_id != network_id
                connectivity_changed = state.identity.on_network != on_network
                expired = ts - state.identity.last_seen_at > self.identity_ttl
                new_evidence = network_changed or connectivity_changed or expired
                policy = (
                    replace(state.policy, version=state.policy.version + 1)
                    if new_evidence and not state.awaiting_fresh_evidence
                    else state.policy
                )
                entries[idx] = _DeviceState(
                    identity=identity,
                    policy=policy,
                    baseline_policy=state.baseline_policy,
                    counters=state.counters,
                    awaiting_fresh_evidence=False,
                )
                event_kind = "identity_rebound" if new_evidence else "identity_refreshed"
                self._emit(
                    event_kind,
                    serial,
                    f"client_id={client_id}, network_id={network_id}, on_network={on_network}",
                )
                return identity

        base = baseline_policy or DevicePolicy()
        entries.append(
            _DeviceState(
                identity=identity,
                policy=base,
                baseline_policy=base,
                counters=TrafficCounters(telemetry_at=ts, window_started_at=ts),
            )
        )
        self._emit("identity_bound", serial, f"client_id={client_id}, network_id={network_id}")
        return identity

    def _resolve_active_state(self, serial: str) -> _DeviceState:
        entries = self._devices.get(serial)
        if not entries:
            raise GatewayError(
                GatewayErrorCode.NOT_FOUND,
                f"Устройство с serial '{serial}' не зарегистрировано на шлюзе.",
            )
        if len(entries) > 1:
            raise GatewayError(
                GatewayErrorCode.AMBIGUOUS_IDENTITY,
                f"Неоднозначная привязка для serial '{serial}': найдено клиентов ({len(entries)}).",
            )

        state = entries[0]
        identity = state.identity
        if not identity.on_network or identity.network_id != self.authorized_network_id:
            raise GatewayError(
                GatewayErrorCode.OFF_NETWORK,
                f"Устройство '{serial}' находится вне авторизованной сети '{self.authorized_network_id}'.",
            )
        if any(
            candidate.identity.client_id == identity.client_id
            and candidate.identity.network_id == identity.network_id
            for other, candidates in self._devices.items() if other != serial
            for candidate in candidates
        ):
            raise GatewayError(
                GatewayErrorCode.AMBIGUOUS_IDENTITY,
                "Клиент шлюза связан с несколькими телефонами.",
            )
        if state.awaiting_fresh_evidence:
            raise GatewayError(
                GatewayErrorCode.STALE_IDENTITY,
                f"После перезапуска шлюза требуется свежее подтверждение клиента для '{serial}'.",
            )
        if (self.now() - identity.last_seen_at) > self.identity_ttl:
            raise GatewayError(
                GatewayErrorCode.STALE_IDENTITY,
                f"Привязка устройства '{serial}' устарела (превышен TTL {self.identity_ttl}с).",
            )
        return state

    def get_identity(self, serial: str) -> DeviceIdentity:
        """Проверить и вернуть актуальную привязку устройства."""
        return self._resolve_active_state(serial).identity

    def get_policy(self, serial: str) -> DevicePolicy:
        """Вернуть текущую политику устройства."""
        return self._resolve_active_state(serial).policy

    def apply_policy(
        self,
        serial: str,
        expected_version: int,
        *,
        isolated: bool | None = None,
        allow_internet: bool | None = None,
        allow_lan: bool | None = None,
    ) -> DevicePolicy:
        """Изменить политику устройства с проверкой версии (CAS)."""
        state = self._resolve_active_state(serial)
        current = state.policy
        if current.version != expected_version:
            raise GatewayError(
                GatewayErrorCode.CAS_CONFLICT,
                f"Конфликт версии политики для '{serial}': ожидалась {expected_version}, текущая {current.version}.",
            )

        updated = DevicePolicy(
            isolated=current.isolated if isolated is None else isolated,
            allow_internet=current.allow_internet if allow_internet is None else allow_internet,
            allow_lan=current.allow_lan if allow_lan is None else allow_lan,
            version=current.version + 1,
        )
        state.policy = updated
        self._emit(
            "policy_applied",
            serial,
            f"v{updated.version} isolated={updated.isolated}",
        )
        return updated

    def restore_policy(self, serial: str, expected_version: int) -> DevicePolicy:
        """Восстановить базовую политику устройства с проверкой версии (CAS)."""
        state = self._resolve_active_state(serial)
        current = state.policy
        if current.version != expected_version:
            raise GatewayError(
                GatewayErrorCode.CAS_CONFLICT,
                f"Конфликт версии при восстановлении политики для '{serial}': "
                f"ожидалась {expected_version}, текущая {current.version}.",
            )

        restored = replace(state.baseline_policy, version=current.version + 1)
        state.policy = restored
        self._emit("policy_restored", serial, f"v{restored.version}")
        return restored

    def record_traffic(
        self,
        serial: str,
        *,
        ip_version: int,
        transport: str,
        bytes_count: int,
        direction: str = "egress",
        destination: str = "internet",
    ) -> TrafficCounters:
        """Смоделировать прохождение трафика клиента через шлюз."""
        if type(bytes_count) is not int or bytes_count < 0:
            raise GatewayError(
                GatewayErrorCode.INVALID_ARGUMENT,
                "Количество байт не может быть отрицательным.",
            )
        if ip_version not in (4, 6):
            raise GatewayError(
                GatewayErrorCode.INVALID_ARGUMENT,
                f"Неподдерживаемая версия IP: {ip_version}.",
            )
        transport_norm = transport.lower()
        if transport_norm not in ("tcp", "udp"):
            raise GatewayError(
                GatewayErrorCode.INVALID_ARGUMENT,
                f"Неподдерживаемый транспортный протокол: {transport}.",
            )

        if direction not in {"ingress", "egress"} or destination not in {"internet", "lan"}:
            raise GatewayError(GatewayErrorCode.INVALID_ARGUMENT, "Неизвестное направление трафика.")

        state = self._resolve_active_state(serial)
        policy = state.policy
        allowed = policy.allow_internet if destination == "internet" else policy.allow_lan
        if policy.isolated or not allowed:
            self._emit("traffic_blocked", serial, f"{transport_norm}/ip{ip_version} {bytes_count}B")
            return state.counters

        c = state.counters
        ts = self.now()
        updated = replace(
            c,
            ipv4_bytes=c.ipv4_bytes + (bytes_count if ip_version == 4 else 0),
            ipv6_bytes=c.ipv6_bytes + (bytes_count if ip_version == 6 else 0),
            tcp_bytes=c.tcp_bytes + (bytes_count if transport_norm == "tcp" else 0),
            udp_bytes=c.udp_bytes + (bytes_count if transport_norm == "udp" else 0),
            ipv4_packets=c.ipv4_packets + (ip_version == 4),
            ipv6_packets=c.ipv6_packets + (ip_version == 6),
            ingress_bytes=c.ingress_bytes + (bytes_count if direction == "ingress" else 0),
            egress_bytes=c.egress_bytes + (bytes_count if direction == "egress" else 0),
            ingress_packets=c.ingress_packets + (direction == "ingress"),
            egress_packets=c.egress_packets + (direction == "egress"),
            last_activity_at=ts,
            telemetry_at=ts,
        )
        state.counters = updated
        self._emit("traffic_recorded", serial, f"{transport_norm}/ip{ip_version} +{bytes_count}B")
        return updated

    def get_telemetry(self, serial: str, *, allow_stale: bool = False) -> TelemetrySnapshot:
        """Получить снимок телеметрии устройства; отклонять устаревшую при allow_stale=False."""
        state = self._resolve_active_state(serial)
        is_stale = (self.now() - state.counters.telemetry_at) > self.telemetry_ttl
        if is_stale and not allow_stale:
            raise GatewayError(
                GatewayErrorCode.STALE_TELEMETRY,
                f"Телеметрия устройства '{serial}' устарела (превышен TTL {self.telemetry_ttl}с).",
            )
        return TelemetrySnapshot(
            serial=serial,
            client_id=state.identity.client_id,
            counters=state.counters,
            is_stale=is_stale,
        )

    def reset_counters(self, serial: str) -> TrafficCounters:
        """Сбросить счётчики устройства и увеличить поколение (generation)."""
        state = self._resolve_active_state(serial)
        next_gen = state.counters.generation + 1
        ts = self.now()
        reset = TrafficCounters(generation=next_gen, telemetry_at=ts, window_started_at=ts)
        state.counters = reset
        self._emit("counters_reset", serial, f"generation={next_gen}")
        return reset

    def restart(self) -> None:
        """Перезапустить шлюз для репетиции: сбросить телеметрию, версии политик и свежесть клиентов."""
        ts = self.now()
        device_count = 0
        for entries in self._devices.values():
            for state in entries:
                device_count += 1
                state.policy = replace(state.policy, version=state.policy.version + 1)
                state.counters = TrafficCounters(
                    generation=state.counters.generation + 1,
                    telemetry_at=ts,
                    window_started_at=ts,
                )
                state.awaiting_fresh_evidence = True
        self._emit("gateway_restarted", "*", f"devices={device_count}")
