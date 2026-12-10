"""Хранилище универсальной сетевой архитектуры DroidHub (каскады, привязки, состояние выхода)."""

from __future__ import annotations

from contextlib import closing
from dataclasses import asdict, dataclass, field, replace
from datetime import datetime, timezone
import json
from pathlib import Path
import sqlite3
from uuid import uuid4

from desktop.link_storage import get_default_storage_dir

TRANSPORT_MODES = ("vless_cascade", "http_proxy", "socks5_proxy", "direct")


def default_network_db_path() -> Path:
    return get_default_storage_dir() / "network-module.sqlite3"


def _utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="seconds")


@dataclass(frozen=True)
class CascadeProfile:
    """Универсальный профиль каскада или выходного узла (не привязан к конкретному серверу)."""

    id: str
    name: str
    protocol: str = "vless_cascade"  # vless_cascade | socks5_proxy | http_proxy | direct
    entry_host: str = ""
    entry_port: int = 443
    exit_host: str = ""
    exit_port: int = 8443
    expected_country: str = ""  # ISO-2 (NL, DE, US) или ANY_FOREIGN
    vless_template: str = ""  # Шаблон с плейсхолдерами {uuid}, {slot}, {entry_host}, {entry_port}
    notes: str = ""
    is_active: bool = False
    updated_at: str = field(default_factory=_utc_now)


@dataclass(frozen=True)
class PhoneNetworkBinding:
    """Сетевая привязка конкретного телефона (по USB serial)."""

    serial: str
    slot_name: str = ""  # Например, phone-01
    mode: str = "vless_cascade"  # vless_cascade | http_proxy | socks5_proxy | direct
    cascade_id: str = ""
    endpoint: str = ""  # host:port для http/socks5 или резервный адрес
    vless_uri: str = ""  # Готовая vless:// ссылка или генерируется из шаблона каскада
    expected_country: str = ""  # ISO-2 или ANY_FOREIGN; пусто = брать из каскада или не проверять
    rotation_url: str = ""  # URL для ротации IP (мобильный/резидентный прокси)
    updated_at: str = field(default_factory=_utc_now)


@dataclass(frozen=True)
class PhoneRouteObservation:
    profile_key: str
    transport_id: str
    adb_instance: str
    application: str
    android_internet: str


@dataclass(frozen=True)
class PhoneExitState:
    """Последнее наблюдаемое состояние выхода телефона в интернет."""

    serial: str
    exit_ip: str = ""
    country_code: str = ""
    country_name: str = ""
    city: str = ""
    isp: str = ""
    vpn_active: bool | None = None
    http_proxy: str = ""
    private_dns_mode: str = ""
    wifi_ssid: str = ""
    probe_method: str = ""
    checked_at: str = ""
    last_error: str = ""
    route: PhoneRouteObservation | None = None


class NetworkStore:
    """SQLite-хранилище каскадов, привязок телефонов и кэша проверок IP/страны."""

    def __init__(self, db_path: Path | None = None) -> None:
        self._path = Path(db_path) if db_path is not None else default_network_db_path()

    @property
    def path(self) -> Path:
        return self._path

    def _connect(self) -> sqlite3.Connection:
        self._path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        conn = sqlite3.connect(self._path, timeout=2.0)
        conn.row_factory = sqlite3.Row
        self._ensure_schema(conn)
        return conn

    def _ensure_schema(self, db: sqlite3.Connection) -> None:
        version = db.execute("PRAGMA user_version").fetchone()[0]
        if version == 0:
            with db:
                db.execute("""
                    CREATE TABLE IF NOT EXISTS cascade_profiles (
                        id TEXT PRIMARY KEY,
                        name TEXT NOT NULL,
                        protocol TEXT NOT NULL,
                        entry_host TEXT NOT NULL,
                        entry_port INTEGER NOT NULL,
                        exit_host TEXT NOT NULL,
                        exit_port INTEGER NOT NULL,
                        expected_country TEXT NOT NULL,
                        vless_template TEXT NOT NULL,
                        notes TEXT NOT NULL,
                        is_active INTEGER NOT NULL DEFAULT 0,
                        updated_at TEXT NOT NULL
                    )
                """)
                db.execute("""
                    CREATE TABLE IF NOT EXISTS phone_bindings (
                        serial TEXT PRIMARY KEY,
                        slot_name TEXT NOT NULL,
                        mode TEXT NOT NULL,
                        cascade_id TEXT NOT NULL,
                        endpoint TEXT NOT NULL,
                        vless_uri TEXT NOT NULL,
                        expected_country TEXT NOT NULL,
                        rotation_url TEXT NOT NULL,
                        updated_at TEXT NOT NULL
                    )
                """)
                db.execute("""
                    CREATE TABLE IF NOT EXISTS phone_exit_states (
                        serial TEXT PRIMARY KEY,
                        exit_ip TEXT NOT NULL,
                        country_code TEXT NOT NULL,
                        country_name TEXT NOT NULL,
                        city TEXT NOT NULL,
                        isp TEXT NOT NULL,
                        vpn_active INTEGER,
                        http_proxy TEXT NOT NULL,
                        private_dns_mode TEXT NOT NULL,
                        wifi_ssid TEXT NOT NULL,
                        probe_method TEXT NOT NULL,
                        checked_at TEXT NOT NULL,
                        last_error TEXT NOT NULL
                    )
                """)
                db.execute("PRAGMA user_version = 1")
        elif version != 1:
            raise sqlite3.OperationalError(f"Неподдерживаемая версия БД сети: {version}")
        # Отдельная таблица позволяет предыдущей версии продолжать читать базу после отката.
        db.execute("""
            CREATE TABLE IF NOT EXISTS phone_route_observations (
                serial TEXT PRIMARY KEY,
                checked_at TEXT NOT NULL,
                evidence TEXT NOT NULL
            )
        """)

    # --- Каскады и узлы ---

    def list_cascades(self) -> list[CascadeProfile]:
        with closing(self._connect()) as db:
            rows = db.execute(
                "SELECT * FROM cascade_profiles ORDER BY is_active DESC, name COLLATE NOCASE"
            ).fetchall()
        return [self._row_to_cascade(row) for row in rows]

    def get_cascade(self, cascade_id: str) -> CascadeProfile | None:
        if not cascade_id:
            return None
        with closing(self._connect()) as db:
            row = db.execute("SELECT * FROM cascade_profiles WHERE id = ?", (cascade_id,)).fetchone()
        return self._row_to_cascade(row) if row is not None else None

    def get_active_cascade(self) -> CascadeProfile | None:
        with closing(self._connect()) as db:
            row = db.execute("SELECT * FROM cascade_profiles WHERE is_active = 1 LIMIT 1").fetchone()
        return self._row_to_cascade(row) if row is not None else None

    def save_cascade(self, profile: CascadeProfile) -> CascadeProfile:
        cid = profile.id.strip() or uuid4().hex[:12]
        name = profile.name.strip()
        if not name:
            raise ValueError("Укажите название каскада или сервера.")
        protocol = profile.protocol if profile.protocol in TRANSPORT_MODES else "vless_cascade"
        country = profile.expected_country.strip().upper()
        updated = _utc_now()
        saved = CascadeProfile(
            id=cid,
            name=name,
            protocol=protocol,
            entry_host=profile.entry_host.strip(),
            entry_port=int(profile.entry_port or 443),
            exit_host=profile.exit_host.strip(),
            exit_port=int(profile.exit_port or 8443),
            expected_country=country,
            vless_template=profile.vless_template.strip(),
            notes=profile.notes.strip(),
            is_active=bool(profile.is_active),
            updated_at=updated,
        )
        with closing(self._connect()) as db:
            with db:
                if saved.is_active:
                    db.execute("UPDATE cascade_profiles SET is_active = 0")
                db.execute(
                    """
                    INSERT INTO cascade_profiles (
                        id, name, protocol, entry_host, entry_port, exit_host, exit_port,
                        expected_country, vless_template, notes, is_active, updated_at
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    ON CONFLICT(id) DO UPDATE SET
                        name = excluded.name,
                        protocol = excluded.protocol,
                        entry_host = excluded.entry_host,
                        entry_port = excluded.entry_port,
                        exit_host = excluded.exit_host,
                        exit_port = excluded.exit_port,
                        expected_country = excluded.expected_country,
                        vless_template = excluded.vless_template,
                        notes = excluded.notes,
                        is_active = excluded.is_active,
                        updated_at = excluded.updated_at
                    """,
                    (
                        saved.id, saved.name, saved.protocol, saved.entry_host, saved.entry_port,
                        saved.exit_host, saved.exit_port, saved.expected_country, saved.vless_template,
                        saved.notes, 1 if saved.is_active else 0, saved.updated_at,
                    ),
                )
        return saved

    def set_active_cascade(self, cascade_id: str) -> CascadeProfile | None:
        with closing(self._connect()) as db:
            row = db.execute("SELECT * FROM cascade_profiles WHERE id = ?", (cascade_id,)).fetchone()
            if row is None:
                return None
            with db:
                db.execute("UPDATE cascade_profiles SET is_active = 0")
                db.execute(
                    "UPDATE cascade_profiles SET is_active = 1, updated_at = ? WHERE id = ?",
                    (_utc_now(), cascade_id),
                )
        return self.get_cascade(cascade_id)

    def delete_cascade(self, cascade_id: str) -> None:
        with closing(self._connect()) as db:
            with db:
                db.execute("DELETE FROM cascade_profiles WHERE id = ?", (cascade_id,))

    # --- Привязки телефонов ---

    def list_bindings(self) -> dict[str, PhoneNetworkBinding]:
        with closing(self._connect()) as db:
            rows = db.execute("SELECT * FROM phone_bindings ORDER BY slot_name, serial").fetchall()
        return {row["serial"]: self._row_to_binding(row) for row in rows}

    def get_binding(self, serial: str) -> PhoneNetworkBinding | None:
        with closing(self._connect()) as db:
            row = db.execute("SELECT * FROM phone_bindings WHERE serial = ?", (serial,)).fetchone()
        return self._row_to_binding(row) if row is not None else None

    def save_binding(self, binding: PhoneNetworkBinding) -> PhoneNetworkBinding:
        serial = binding.serial.strip()
        if not serial:
            raise ValueError("Серийный номер телефона обязателен.")
        mode = binding.mode if binding.mode in TRANSPORT_MODES else "vless_cascade"
        saved = PhoneNetworkBinding(
            serial=serial,
            slot_name=binding.slot_name.strip(),
            mode=mode,
            cascade_id=binding.cascade_id.strip(),
            endpoint=binding.endpoint.strip(),
            vless_uri=binding.vless_uri.strip(),
            expected_country=binding.expected_country.strip().upper(),
            rotation_url=binding.rotation_url.strip(),
            updated_at=_utc_now(),
        )
        with closing(self._connect()) as db:
            with db:
                db.execute(
                    """
                    INSERT INTO phone_bindings (
                        serial, slot_name, mode, cascade_id, endpoint,
                        vless_uri, expected_country, rotation_url, updated_at
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                    ON CONFLICT(serial) DO UPDATE SET
                        slot_name = excluded.slot_name,
                        mode = excluded.mode,
                        cascade_id = excluded.cascade_id,
                        endpoint = excluded.endpoint,
                        vless_uri = excluded.vless_uri,
                        expected_country = excluded.expected_country,
                        rotation_url = excluded.rotation_url,
                        updated_at = excluded.updated_at
                    """,
                    (
                        saved.serial, saved.slot_name, saved.mode, saved.cascade_id,
                        saved.endpoint, saved.vless_uri, saved.expected_country,
                        saved.rotation_url, saved.updated_at,
                    ),
                )
        return saved

    def delete_binding(self, serial: str) -> None:
        with closing(self._connect()) as db:
            with db:
                db.execute("DELETE FROM phone_bindings WHERE serial = ?", (serial,))

    # --- Состояния выхода ---

    def list_exit_states(self) -> dict[str, PhoneExitState]:
        with closing(self._connect()) as db:
            rows = db.execute(self._EXIT_QUERY).fetchall()
        return {row["serial"]: self._row_to_exit_state(row) for row in rows}

    def get_exit_state(self, serial: str) -> PhoneExitState | None:
        with closing(self._connect()) as db:
            row = db.execute(self._EXIT_QUERY + " WHERE state.serial = ?", (serial,)).fetchone()
        return self._row_to_exit_state(row) if row is not None else None

    def save_exit_state(self, state: PhoneExitState) -> PhoneExitState:
        vpn_val = None if state.vpn_active is None else (1 if state.vpn_active else 0)
        saved = PhoneExitState(
            serial=state.serial.strip(),
            exit_ip=state.exit_ip.strip(),
            country_code=state.country_code.strip().upper(),
            country_name=state.country_name.strip(),
            city=state.city.strip(),
            isp=state.isp.strip(),
            vpn_active=state.vpn_active,
            http_proxy=state.http_proxy.strip(),
            private_dns_mode=state.private_dns_mode.strip(),
            wifi_ssid=state.wifi_ssid.strip(),
            probe_method=state.probe_method.strip(),
            checked_at=state.checked_at or _utc_now(),
            last_error=state.last_error.strip(),
            route=state.route,
        )
        with closing(self._connect()) as db:
            with db:
                db.execute(
                    """
                    INSERT INTO phone_exit_states (
                        serial, exit_ip, country_code, country_name, city, isp,
                        vpn_active, http_proxy, private_dns_mode, wifi_ssid,
                        probe_method, checked_at, last_error
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    ON CONFLICT(serial) DO UPDATE SET
                        exit_ip = excluded.exit_ip,
                        country_code = excluded.country_code,
                        country_name = excluded.country_name,
                        city = excluded.city,
                        isp = excluded.isp,
                        vpn_active = excluded.vpn_active,
                        http_proxy = excluded.http_proxy,
                        private_dns_mode = excluded.private_dns_mode,
                        wifi_ssid = excluded.wifi_ssid,
                        probe_method = excluded.probe_method,
                        checked_at = excluded.checked_at,
                        last_error = excluded.last_error
                    """,
                    (
                        saved.serial, saved.exit_ip, saved.country_code, saved.country_name,
                        saved.city, saved.isp, vpn_val, saved.http_proxy,
                        saved.private_dns_mode, saved.wifi_ssid, saved.probe_method,
                        saved.checked_at, saved.last_error,
                    ),
                )
                if saved.route is not None:
                    db.execute(
                        "INSERT OR REPLACE INTO phone_route_observations VALUES (?, ?, ?)",
                        (saved.serial, saved.checked_at, json.dumps(asdict(saved.route))),
                    )
                else:
                    db.execute("DELETE FROM phone_route_observations WHERE serial = ?", (saved.serial,))
        return saved

    @staticmethod
    def _row_to_cascade(row: sqlite3.Row) -> CascadeProfile:
        return CascadeProfile(
            id=row["id"],
            name=row["name"],
            protocol=row["protocol"],
            entry_host=row["entry_host"],
            entry_port=int(row["entry_port"]),
            exit_host=row["exit_host"],
            exit_port=int(row["exit_port"]),
            expected_country=row["expected_country"],
            vless_template=row["vless_template"],
            notes=row["notes"],
            is_active=bool(row["is_active"]),
            updated_at=row["updated_at"],
        )

    @staticmethod
    def _row_to_binding(row: sqlite3.Row) -> PhoneNetworkBinding:
        return PhoneNetworkBinding(
            serial=row["serial"],
            slot_name=row["slot_name"],
            mode=row["mode"],
            cascade_id=row["cascade_id"],
            endpoint=row["endpoint"],
            vless_uri=row["vless_uri"],
            expected_country=row["expected_country"],
            rotation_url=row["rotation_url"],
            updated_at=row["updated_at"],
        )

    _EXIT_QUERY = """
        SELECT state.*, route.evidence FROM phone_exit_states AS state
        LEFT JOIN phone_route_observations AS route
            ON route.serial = state.serial AND route.checked_at = state.checked_at
    """

    @staticmethod
    def _row_to_exit_state(row: sqlite3.Row) -> PhoneExitState:
        vpn_raw = row["vpn_active"]
        state = PhoneExitState(
            serial=row["serial"],
            exit_ip=row["exit_ip"],
            country_code=row["country_code"],
            country_name=row["country_name"],
            city=row["city"],
            isp=row["isp"],
            vpn_active=None if vpn_raw is None else bool(vpn_raw),
            http_proxy=row["http_proxy"],
            private_dns_mode=row["private_dns_mode"],
            wifi_ssid=row["wifi_ssid"],
            probe_method=row["probe_method"],
            checked_at=row["checked_at"],
            last_error=row["last_error"],
        )
        if not row["evidence"]:
            return state
        try:
            return replace(state, route=PhoneRouteObservation(**json.loads(row["evidence"])))
        except (ValueError, TypeError):
            return state
