"""Durable, payload-free history of commands sent to a local USB phone."""

from contextlib import closing, contextmanager
from dataclasses import dataclass
from hashlib import sha256
import os
from pathlib import Path
import re
import sqlite3
from time import time_ns
from uuid import uuid4

from desktop.link_storage import get_default_storage_dir


class InputJournalError(RuntimeError):
    """The device has an unresolved command or its history cannot be verified."""


@dataclass(frozen=True)
class InputIntent:
    id: str
    action: str


class InputJournal:
    def __init__(self, directory: Path | None = None) -> None:
        self.directory = directory if directory is not None else get_default_storage_dir() / "device-input"
        self.path = self.directory.parent / "usb-input.sqlite3"

    @staticmethod
    def _identity(serial: str) -> str:
        return sha256(serial.encode("utf-8")).hexdigest()

    @contextmanager
    def _connect(self, *, write: bool = False):
        try:
            if write:
                self.directory.mkdir(mode=0o700, parents=True, exist_ok=True)
                os.close(os.open(self.path, os.O_CREAT | os.O_RDWR, 0o600))
            mode = "rw" if write else "ro"
            with closing(sqlite3.connect(f"{self.path.as_uri()}?mode={mode}", uri=True, timeout=1.5)) as db:
                if write:
                    db.execute("""
                        CREATE TABLE IF NOT EXISTS input_commands (
                            id TEXT PRIMARY KEY, target TEXT NOT NULL, action TEXT NOT NULL,
                            status TEXT NOT NULL CHECK(status IN ('unknown','confirmed','not_sent','reconciled')),
                            created INTEGER NOT NULL
                        )
                    """)
                    db.execute("""
                        CREATE UNIQUE INDEX IF NOT EXISTS one_pending_per_target
                        ON input_commands(target) WHERE status = 'unknown'
                    """)
                with db:
                    yield db
        except (sqlite3.Error, OSError) as exc:
            raise InputJournalError("Не удалось проверить журнал команд USB.") from exc

    def pending(self, serial: str) -> InputIntent | None:
        try:
            self.path.stat()
        except FileNotFoundError:
            return None
        except OSError as exc:
            raise InputJournalError("Не удалось проверить журнал команд USB.") from exc
        with self._connect() as db:
            tables = db.execute("SELECT name FROM sqlite_master WHERE type = 'table'").fetchall()
            if not tables:
                # A process can stop after creating the file, before it can record or send a command.
                return None
            row = db.execute(
                "SELECT id, action FROM input_commands WHERE target = ? AND status = 'unknown'",
                (self._identity(serial),),
            ).fetchone()
        return InputIntent(*row) if row is not None else None

    def require_clear(self, serial: str, *, reconcile_action: str | None = None) -> None:
        pending = self.pending(serial)
        if pending is not None and pending.action != reconcile_action:
            raise InputJournalError("Исход команды USB неизвестен. Сначала сверьте состояние телефона.")

    def begin(self, serial: str, action: str) -> InputIntent:
        if not re.fullmatch(r"[a-z][a-z0-9_]{0,39}", action):
            raise ValueError("Invalid USB input action")
        intent = InputIntent(uuid4().hex, action)
        with self._connect(write=True) as db:
            db.execute(
                "INSERT INTO input_commands VALUES (?, ?, ?, 'unknown', ?)",
                (intent.id, self._identity(serial), intent.action, time_ns()),
            )
        return intent

    def finish(self, serial: str, intent: InputIntent, status: str) -> None:
        if status not in {"confirmed", "not_sent", "reconciled"}:
            raise ValueError("Invalid USB input outcome")
        with self._connect(write=True) as db:
            changed = db.execute(
                """UPDATE input_commands SET status = ? WHERE id = ? AND target = ?
                   AND action = ? AND status = 'unknown'""",
                (status, intent.id, self._identity(serial), intent.action),
            ).rowcount
            if changed != 1:
                raise InputJournalError("Запись о команде USB уже изменилась.")
