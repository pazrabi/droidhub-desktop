"""Журнал назначения и восстановления системного HTTP-прокси Android."""

from __future__ import annotations

from collections.abc import Callable, Sequence
from contextlib import ExitStack, closing
from dataclasses import dataclass
from datetime import datetime, timezone
from hashlib import sha256
from pathlib import Path
import sqlite3
from typing import Literal
from uuid import uuid4

from desktop.adb_client import AdbClient, AdbClientError, DeviceInfo
from desktop.device_input import DeviceInputBusyError, claim_device_input, device_input_journal
from desktop.input_journal import InputJournal, InputJournalError
from desktop.readiness_runtime import ReadinessBusyError, claim_journal_writer
from desktop.usb_proxy import (
    UNSET_PROXY, USBProxyError, _capture_proxy_inventory, _check_proxy_server,
    _setting, _target, validate_proxy_endpoint,
)

Status = Literal["read", "applied", "cleared", "restored", "unknown", "conflict", "failed", "cancelled"]
_DISABLED = ":0"


@dataclass(frozen=True)
class NetworkResult:
    serial: str
    ok: bool
    message: str
    status: Status
    observed: str | None = None
    assigned: str | None = None
    checked_at: str | None = None


class NetworkProfiles:
    """Последовательные действия с журналом намерений до каждой записи по USB."""

    def __init__(self, adb: AdbClient, db_path: Path) -> None:
        self._adb = adb
        self._path = db_path

    def run(
        self,
        serials: Sequence[str],
        action: str,
        endpoint: str | None = None,
        *,
        cancelled: Callable[[], bool] | None = None,
    ) -> list[NetworkResult]:
        unique = list(dict.fromkeys(serials))
        if not unique:
            return []
        if action not in {"read", "apply", "clear", "restore"}:
            return [NetworkResult(serial, False, "Неизвестное действие.", "failed") for serial in unique]
        if action == "apply" and not validate_proxy_endpoint(endpoint):
            return [
                NetworkResult(serial, False, "Введите HTTP-прокси в формате host:port.", "failed")
                for serial in unique
            ]

        if cancelled is not None and cancelled():
            return [self._cancelled(serial) for serial in unique]
        try:
            devices, instance = _capture_proxy_inventory(self._adb)
            inventory_error = None
        except USBProxyError as exc:
            devices, instance, inventory_error = [], None, exc
        except (AdbClientError, OSError):
            devices, instance = [], None
            inventory_error = USBProxyError("Не удалось получить список USB-телефонов.")

        results = []
        for serial in unique:
            if cancelled is not None and cancelled():
                results.append(self._cancelled(serial))
                continue
            try:
                with ExitStack() as owner:
                    journal = (
                        device_input_journal() if action == "read"
                        else owner.enter_context(claim_device_input(serial))
                    )
                    results.append(
                        self._run_one(serial, devices, instance, inventory_error, action, endpoint, cancelled, journal)
                    )
            except InputJournalError:
                results.append(NetworkResult(serial, False, "Проверьте исход предыдущей команды.", "unknown"))
            except (USBProxyError, DeviceInputBusyError) as exc:
                results.append(NetworkResult(serial, False, str(exc), "failed"))
            except ReadinessBusyError:
                results.append(NetworkResult(serial, False, "Для телефона уже выполняется сетевое действие.", "failed"))
            except (AdbClientError, OSError, sqlite3.Error):
                results.append(NetworkResult(serial, False, "Не удалось открыть журнал или прочитать USB.", "failed"))
        return results

    def saved_proxy_profiles(self) -> dict[str, str]:
        if not self._path.exists():
            return {}
        with closing(sqlite3.connect(self._path, timeout=0.25)) as db:
            self._open_schema(db)
            return dict(db.execute("SELECT name, endpoint FROM http_proxy_profiles ORDER BY name"))

    def save_proxy_profile(self, name: str, endpoint: str) -> None:
        name = name.strip()
        if not name or len(name) > 60 or not name.isprintable() or not validate_proxy_endpoint(endpoint):
            raise ValueError("Проверьте имя профиля и адрес прокси.")
        self._path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        with closing(sqlite3.connect(self._path, timeout=0.25)) as db:
            self._open_schema(db)
            with db:
                db.execute("""
                    INSERT INTO http_proxy_profiles VALUES (?, ?)
                """, (name, endpoint))

    @staticmethod
    def _cancelled(serial: str) -> NetworkResult:
        return NetworkResult(serial, False, "Действие отменено до отправки.", "cancelled")

    def _open_schema(self, db: sqlite3.Connection) -> None:
        version = db.execute("PRAGMA user_version").fetchone()[0]
        if version == 0:
            with db:
                db.execute("""
                    CREATE TABLE IF NOT EXISTS proxy_state (
                        serial TEXT PRIMARY KEY,
                        original TEXT NOT NULL,
                        confirmed TEXT NOT NULL,
                        requested TEXT,
                        action TEXT NOT NULL,
                        operation_id TEXT NOT NULL,
                        transport_id TEXT NOT NULL,
                        updated_at TEXT NOT NULL
                    )
                """)
        if version in {0, 1}:
            with db:
                db.execute("""
                    CREATE TABLE IF NOT EXISTS http_proxy_profiles (
                        name TEXT PRIMARY KEY,
                        endpoint TEXT NOT NULL
                    )
                """)
                db.execute("PRAGMA user_version = 2")
        elif version != 2:
            raise sqlite3.OperationalError("Несовместимая версия журнала прокси.")

    def _observe(self, read: Callable[[str], str]) -> tuple[str | None, str | None]:
        if read("global_http_proxy_pac") not in UNSET_PROXY:
            return None, "Настроен PAC-прокси."
        observed = read("http_proxy")
        if observed in UNSET_PROXY:
            observed = _DISABLED
        if observed != _DISABLED and not validate_proxy_endpoint(observed):
            return None, "В Android задан сторонний прокси."
        host = read("global_http_proxy_host")
        if host not in UNSET_PROXY:
            port = read("global_http_proxy_port")
            exclusions = read("global_http_proxy_exclusion_list")
            if f"{host}:{port}" != observed or exclusions not in UNSET_PROXY:
                return None, "Прокси настроен отдельно в Android."
        return observed, None

    def _run_one(
        self, serial: str, devices: Sequence[DeviceInfo], instance: str | None,
        inventory_error: USBProxyError | None, action: str, endpoint: str | None, cancelled: Callable[[], bool] | None,
        journal: InputJournal,
    ) -> NetworkResult:
        self._path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        lock_id = sha256(serial.encode()).hexdigest()
        lock_path = self._path.with_name(f"{self._path.name}.{lock_id}")
        with claim_journal_writer(lock_path), closing(sqlite3.connect(self._path)) as db:
            db.row_factory = sqlite3.Row
            self._open_schema(db)
            state = db.execute("SELECT * FROM proxy_state WHERE serial = ?", (serial,)).fetchone()
            try:
                if inventory_error is not None:
                    raise inventory_error
                transport = _target(devices, serial)
                return self._operate(db, state, serial, transport, instance, action, endpoint, cancelled, journal)
            except (USBProxyError, AdbClientError, OSError, sqlite3.Error):
                if state is not None and state["requested"] is not None:
                    return NetworkResult(
                        serial, False, "Исход неизвестен. Перечитайте настройки после подключения телефона.",
                        "unknown", assigned=state["requested"],
                    )
                raise

    def _operate(
        self, db: sqlite3.Connection, state: sqlite3.Row | None, serial: str, transport: str, instance: str | None,
        action: str, endpoint: str | None, cancelled: Callable[[], bool] | None, journal: InputJournal,
    ) -> NetworkResult:
        pending = state["requested"] if state is not None else None
        assigned = (pending or state["confirmed"]) if state is not None else None
        if pending is not None and action != "read":
            return NetworkResult(serial, False, "Исход неизвестен. Сначала перечитайте настройки.", "unknown", assigned=assigned)

        def read(key: str) -> str:
            _check_proxy_server(instance)
            value = _setting(self._adb, transport, key)
            _check_proxy_server(instance)
            return value

        current, protected = self._observe(read)
        checked = datetime.now(timezone.utc).isoformat(timespec="seconds")
        if protected is not None:
            status = "conflict" if pending is not None or action != "read" else "read"
            return NetworkResult(serial, status == "read", protected, status, assigned=assigned, checked_at=checked)
        assert current is not None

        if action == "read":
            if pending is not None and state is not None:
                if current not in (pending, state["confirmed"]):
                    return NetworkResult(
                        serial, False, "Настройки изменены извне. Запись приостановлена.",
                        "conflict", current, assigned, checked,
                    )
                restored = current == pending and state["action"] == "restore"
                intent = journal.pending(serial)
                if intent is not None and intent.action == "http_proxy":
                    journal.finish(serial, intent, "reconciled")
                self._finish(db, serial, current, checked, restored=restored)
                assigned = None if restored else current
            if assigned is not None and assigned != current:
                return NetworkResult(
                    serial, False, "Настройки изменены извне. Запись приостановлена.",
                    "conflict", current, assigned, checked,
                )
            return NetworkResult(
                serial, True, "Глобальный прокси прочитан.", "read", current, assigned, checked,
            )

        if state is not None and current != state["confirmed"]:
            return NetworkResult(
                serial, False, "Настройки изменены извне. Запись приостановлена.",
                "conflict", current, assigned, checked,
            )
        if action == "restore" and state is None:
            return NetworkResult(serial, False, "Для телефона нет снимка прежних настроек.", "failed", current, None, checked)
        if cancelled is not None and cancelled():
            return self._cancelled(serial)
        original = state["original"] if state is not None else current
        desired = {"apply": endpoint, "clear": _DISABLED, "restore": original}[action]
        if desired != _DISABLED and not validate_proxy_endpoint(desired):
            raise USBProxyError("В журнале прокси сохранено недопустимое значение.")
        if _target(self._adb.list_devices(), serial) != transport:
            raise USBProxyError("USB-подключение изменилось. Перечитайте настройки.")
        _check_proxy_server(instance)

        with db:
            db.execute("""
                INSERT INTO proxy_state VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(serial) DO UPDATE SET requested = excluded.requested,
                    action = excluded.action, operation_id = excluded.operation_id,
                    transport_id = excluded.transport_id, updated_at = excluded.updated_at
            """, (serial, original, current, desired, action, uuid4().hex, transport, checked))
        intent = None
        try:
            intent = journal.begin(serial, "http_proxy")
            _check_proxy_server(instance)
        except (USBProxyError, InputJournalError):
            if intent is not None:
                journal.finish(serial, intent, "not_sent")
            # The intent is durable, but nothing was sent. Restore the prior record.
            with db:
                if state is None:
                    db.execute("DELETE FROM proxy_state WHERE serial = ?", (serial,))
                else:
                    db.execute("""
                        UPDATE proxy_state SET requested = NULL, action = ?, operation_id = ?,
                            transport_id = ?, updated_at = ? WHERE serial = ?
                    """, (
                        state["action"], state["operation_id"], state["transport_id"],
                        state["updated_at"], serial,
                    ))
            raise
        try:
            _setting(self._adb, transport, "http_proxy", desired)
            observed = read("http_proxy")
            if observed in UNSET_PROXY:
                observed = _DISABLED
            if observed != desired or _target(self._adb.list_devices(), serial) != transport:
                raise USBProxyError("Запись не подтверждена.")
            _check_proxy_server(instance)
            checked = datetime.now(timezone.utc).isoformat(timespec="seconds")
            journal.finish(serial, intent, "confirmed")
            self._finish(db, serial, observed, checked, restored=action == "restore")
        except (USBProxyError, InputJournalError, AdbClientError, OSError, sqlite3.Error):
            return NetworkResult(
                serial, False, "Исход неизвестен. Перечитайте настройки.", "unknown", assigned=desired,
            )

        status, message = {
            "apply": ("applied", "Прокси прочитан после записи."),
            "clear": ("cleared", "Сброс прокси подтверждён чтением."),
            "restore": ("restored", "Прежнее значение подтверждено чтением."),
        }[action]
        return NetworkResult(serial, True, message, status, observed, None if action == "restore" else desired, checked)

    @staticmethod
    def _finish(db: sqlite3.Connection, serial: str, observed: str, checked: str, *, restored: bool) -> None:
        with db:
            if restored:
                db.execute("DELETE FROM proxy_state WHERE serial = ?", (serial,))
            else:
                db.execute("""
                    UPDATE proxy_state SET confirmed = ?, requested = NULL, updated_at = ?
                    WHERE serial = ?
                """, (observed, checked, serial))
