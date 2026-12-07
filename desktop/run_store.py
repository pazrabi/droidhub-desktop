"""
SQLite-backed journal for DroidHub Desktop run tracking.

Schema version: 1
"""

import json
import re
import sqlite3
import threading
import time
import uuid
from typing import Any

from desktop.readiness_scenario import USB_SCENARIOS
from desktop.scenario_registry import SCENARIOS
from desktop.scenario_scope import validate_execution_plan, validate_transport_ids

SCHEMA_VERSION = 1
_SQLITE_TIMEOUT = 5.0
_MAX_WAITING_RUNS = 80
_EVENT_ID = re.compile(r"[a-z][a-z0-9_]{0,63}")
_EVENT_CODE = re.compile(r"[A-Z][A-Z0-9_]{0,63}")

# Allowed keys for params
_ALLOWED_PARAMS = frozenset({"parallel", "route"}).union(
    *(definition.parameters for definition in SCENARIOS.values())
)

def read_report_params(scenario: str, payload: str | None) -> dict | None:
    params = json.loads(payload) if payload is not None else None
    if scenario == "account_warmup" and isinstance(params, dict):
        for key in ("login", "password", "accounts_pool"):
            params.pop(key, None)
    return params


# Allowed keys for target result
_ALLOWED_RESULT_FIELDS = frozenset({
    "status", "step", "code", "last_ok_step",
    "safe_retry", "route", "steps", "battery", "device_id",
})

# Terminal target statuses
_TERMINAL_STATUSES = frozenset({"succeeded", "failed", "cancelled"})

_DDL = """\
PRAGMA foreign_keys=ON;

CREATE TABLE IF NOT EXISTS schema_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS runs (
    run_id        TEXT PRIMARY KEY,
    scenario      TEXT NOT NULL,
    request_id    TEXT NOT NULL UNIQUE,
    params        TEXT NOT NULL,   -- JSON
    parent_run_id TEXT,
    status        TEXT NOT NULL DEFAULT 'queued',
    created_at    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS run_scenario_versions (
    run_id   TEXT PRIMARY KEY REFERENCES runs(run_id) ON DELETE CASCADE,
    version  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS run_transport_scopes (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id) ON DELETE CASCADE,
    transport_ids TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS run_execution_plans (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id) ON DELETE CASCADE,
    execution_plan TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS run_cancel_requests (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS run_dispatch_queue (
    position INTEGER PRIMARY KEY,
    run_id TEXT NOT NULL UNIQUE REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS run_dispatch_owners (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS run_targets (
    run_id    TEXT NOT NULL REFERENCES runs(run_id),
    device_id TEXT NOT NULL,
    ord       INTEGER NOT NULL,   -- insertion order
    status    TEXT NOT NULL DEFAULT 'queued',
    result    TEXT,               -- JSON snapshot when terminal
    PRIMARY KEY (run_id, device_id)
);
CREATE TABLE IF NOT EXISTS run_events (
    cursor      INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id      TEXT NOT NULL,
    device_id   TEXT NOT NULL,
    step_id     TEXT,
    status      TEXT NOT NULL,
    code        TEXT,
    created_at  INTEGER NOT NULL,
    FOREIGN KEY (run_id, device_id) REFERENCES run_targets (run_id, device_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS run_targets_device ON run_targets(device_id, run_id);
CREATE INDEX IF NOT EXISTS run_events_run_cursor ON run_events(run_id, cursor);
"""


class RunStore:
    """Persistent SQLite journal for desktop run tracking."""

    def __init__(self, path: str) -> None:
        self._path = path
        self._conn = sqlite3.connect(path, timeout=_SQLITE_TIMEOUT, check_same_thread=False)
        self._conn.row_factory = sqlite3.Row
        self._lock = threading.Lock()
        try:
            self._init_schema()
        except BaseException:
            self._conn.close()
            raise

    # ------------------------------------------------------------------
    # Private helpers
    # ------------------------------------------------------------------

    def _init_schema(self) -> None:
        with self._lock:
            self._enable_wal()
            self._conn.executescript(_DDL)
            # Use INSERT OR IGNORE so two concurrent instances don't collide on
            # the PRIMARY KEY and also don't insert duplicate metadata rows.
            self._conn.execute(
                "INSERT OR IGNORE INTO schema_meta(key,value) VALUES('schema_version',?)",
                (str(SCHEMA_VERSION),),
            )
            self._conn.commit()
            cur = self._conn.execute(
                "SELECT value FROM schema_meta WHERE key='schema_version'"
            )
            row = cur.fetchone()
            stored = int(row["value"])
            if stored != SCHEMA_VERSION:
                raise RuntimeError(
                    f"Unsupported schema version {stored}; expected {SCHEMA_VERSION}"
                )

    def _enable_wal(self) -> None:
        # Two processes changing journal mode on first open can receive SQLITE_BUSY
        # immediately, even when a connection busy timeout is configured.
        deadline = time.monotonic() + _SQLITE_TIMEOUT
        while True:
            try:
                self._conn.execute("PRAGMA journal_mode=WAL").fetchone()
                return
            except sqlite3.OperationalError as exc:
                if exc.sqlite_errorcode & 0xFF not in {sqlite3.SQLITE_BUSY, sqlite3.SQLITE_LOCKED}:
                    raise
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.02)

    @staticmethod
    def _validate_params(params: dict) -> None:
        unknown = set(params) - _ALLOWED_PARAMS
        if unknown:
            raise ValueError(f"Unknown param keys: {sorted(unknown)}")

    @staticmethod
    def _validate_result(result: dict) -> None:
        unknown = set(result) - _ALLOWED_RESULT_FIELDS
        if unknown:
            raise ValueError(f"Unknown result keys: {sorted(unknown)}")

    @staticmethod
    def _compute_run_status(target_rows) -> str:
        """Derive aggregate run status from target rows.

        Rules:
        - All queued                              → queued
        - All terminal, all succeeded             → succeeded
        - All terminal, all failed                → failed
        - All terminal, all cancelled             → cancelled
        - All terminal, some succeeded, rest not  → partial
        - All terminal, none succeeded            → failed
        - Some terminal, some still queued        → running
        """
        statuses = [r["status"] for r in target_rows]
        all_terminal = all(s in _TERMINAL_STATUSES for s in statuses)
        any_terminal = any(s in _TERMINAL_STATUSES for s in statuses)

        if not any_terminal:
            return "running" if "running" in statuses else "queued"

        if not all_terminal:
            # At least one still queued (or non-terminal) → running
            return "running"

        # All terminal from here
        any_succeeded = any(s == "succeeded" for s in statuses)
        all_succeeded = all(s == "succeeded" for s in statuses)
        all_failed = all(s == "failed" for s in statuses)
        all_cancelled = all(s == "cancelled" for s in statuses)

        if all_succeeded:
            return "succeeded"
        if all_failed:
            return "failed"
        if all_cancelled:
            return "cancelled"
        if any_succeeded:
            return "partial"
        return "failed"

    # ------------------------------------------------------------------
    # Public API
    # ------------------------------------------------------------------

    def _matching_request(
        self, request_id: str, scenario: str, targets: list[str], params_json: str,
        parent_run_id: str | None, scenario_version: str | None, transport_ids: dict[str, str] | None,
        execution_plan: dict | None,
    ) -> str | None:
        existing = self._conn.execute(
            """SELECT r.run_id, r.scenario, r.params, r.parent_run_id, v.version, s.transport_ids, p.execution_plan
               FROM runs r LEFT JOIN run_scenario_versions v USING (run_id)
               LEFT JOIN run_transport_scopes s USING (run_id)
               LEFT JOIN run_execution_plans p USING (run_id)
               WHERE r.request_id = ?""",
            (request_id,),
        ).fetchone()
        if existing is None:
            return None
        recorded_version = existing["version"]
        version_matches = (
            recorded_version == scenario_version
            or (recorded_version is None and scenario_version == "1.0.0" and scenario in USB_SCENARIOS)
        )
        scope_json = existing["transport_ids"]
        plan_json = existing["execution_plan"]
        recorded_plan = json.loads(plan_json) if plan_json is not None else None
        # Before plans were recorded, USB runs did not have persisted exclusions.
        plan_matches = recorded_plan == execution_plan or (
            recorded_plan is None and execution_plan == {"route": "usb", "excluded": []}
            and scenario in USB_SCENARIOS
        )
        if (
            (json.loads(scope_json) if scope_json is not None else None) != transport_ids
            or existing["scenario"] != scenario or existing["params"] != params_json
            or existing["parent_run_id"] != parent_run_id or not version_matches or not plan_matches
        ):
            raise ValueError(f"request_id {request_id!r} already exists with a different snapshot")
        run_id = existing["run_id"]
        existing_targets = self._conn.execute(
            "SELECT device_id FROM run_targets WHERE run_id=? ORDER BY ord", (run_id,),
        ).fetchall()
        if [row["device_id"] for row in existing_targets] != targets:
            raise ValueError(f"request_id {request_id!r} already exists with different targets")
        return run_id

    def lookup_request(
        self, *, scenario: str, request_id: str, targets: list[str], params: dict[str, Any],
        parent_run_id: str | None = None, scenario_version: str | None = None,
        transport_ids: dict[str, str] | None = None,
        execution_plan: dict | None = None,
    ) -> str | None:
        """Return the persisted ID of an identical request without claiming the writer."""
        with self._lock:
            return self._matching_request(
                request_id, scenario, targets, json.dumps(params, sort_keys=True),
                parent_run_id, scenario_version, transport_ids, validate_execution_plan(targets, execution_plan),
            )

    def create_run(
        self,
        *,
        scenario: str,
        request_id: str,
        targets: list[str],
        params: dict[str, Any],
        parent_run_id: str | None = None,
        scenario_version: str | None = None,
        transport_ids: dict[str, str] | None = None,
        execution_plan: dict | None = None,
        queued_worker_id: str | None = None,
    ) -> str:
        """Create a new run or return an existing run for the same request_id.

        If request_id already exists, the call is a no-op and returns the
        existing run_id — UNLESS the snapshot differs, which raises ValueError.
        """
        if not targets:
            raise ValueError("targets must be a non-empty list")
        if len(targets) != len(set(targets)):
            raise ValueError("targets must be unique")
        self._validate_params(params)

        params_json = json.dumps(params, sort_keys=True)
        scope = validate_transport_ids(targets, transport_ids)
        plan = validate_execution_plan(targets, execution_plan)

        with self._lock:
            # BEGIN IMMEDIATE acquires a write lock up front, so two concurrent
            # callers with the same request_id are serialized: exactly one will
            # see row=None and INSERT; the other will find the existing row.
            self._conn.execute("BEGIN IMMEDIATE")
            try:
                existing_id = self._matching_request(
                    request_id, scenario, targets, params_json, parent_run_id, scenario_version, scope, plan,
                )
                if existing_id is not None:
                    self._conn.execute("COMMIT")
                    return existing_id

                if queued_worker_id is not None and self._conn.execute(
                    "SELECT COUNT(*) FROM run_dispatch_queue"
                ).fetchone()[0] >= _MAX_WAITING_RUNS:
                    raise RuntimeError("Очередь USB-сценариев заполнена.")
                run_id = queued_worker_id or str(uuid.uuid4())
                self._conn.execute(
                    "INSERT INTO runs(run_id,scenario,request_id,params,parent_run_id,status,created_at)"
                    " VALUES(?,?,?,?,?,?,?)",
                    (run_id, scenario, request_id, params_json, parent_run_id, "queued",
                     int(time.time() * 1000)),
                )
                if scenario_version is not None:
                    self._conn.execute(
                        "INSERT INTO run_scenario_versions(run_id, version) VALUES(?,?)",
                        (run_id, scenario_version),
                    )
                if scope is not None:
                    self._conn.execute(
                        "INSERT INTO run_transport_scopes(run_id,transport_ids) VALUES(?,?)",
                        (run_id, json.dumps(scope, sort_keys=True)),
                    )
                if plan is not None:
                    self._conn.execute(
                        "INSERT INTO run_execution_plans(run_id,execution_plan) VALUES(?,?)",
                        (run_id, json.dumps(plan, sort_keys=True)),
                    )
                for ord_, device_id in enumerate(targets):
                    self._conn.execute(
                        "INSERT INTO run_targets(run_id,device_id,ord,status) VALUES(?,?,?,?)",
                        (run_id, device_id, ord_, "queued"),
                    )
                if queued_worker_id is not None:
                    self._conn.execute("INSERT INTO run_dispatch_queue(run_id) VALUES (?)", (run_id,))
                self._conn.execute("COMMIT")
                return run_id
            except Exception:
                self._conn.execute("ROLLBACK")
                raise

    def waiting_runs(self) -> list[str]:
        with self._lock:
            return [row["run_id"] for row in self._conn.execute("SELECT run_id FROM run_dispatch_queue")]

    def is_waiting(self, run_id: str) -> bool:
        with self._lock:
            return self._conn.execute("SELECT 1 FROM run_dispatch_queue WHERE run_id=?", (run_id,)).fetchone() is not None

    def dispatch_owners(self) -> list[str]:
        with self._lock:
            return [row["run_id"] for row in self._conn.execute("SELECT run_id FROM run_dispatch_owners")]

    def dispatch_queued_run(self, run_id: str, *, owner_budget: int, workers_per_run: int) -> bool:
        """Promote a waiter under the admission lock when all its devices are next in line."""
        with self._lock, self._conn:
            queue = self._conn.execute("SELECT position FROM run_dispatch_queue WHERE run_id=?", (run_id,)).fetchone()
            if queue is None:
                return False
            blocked = self._conn.execute(
                """SELECT 1 FROM run_targets target JOIN run_targets other USING (device_id)
                   LEFT JOIN run_dispatch_queue waiting ON waiting.run_id=other.run_id
                   LEFT JOIN run_dispatch_owners active ON active.run_id=other.run_id
                   WHERE target.run_id=? AND (waiting.position < ? OR active.run_id IS NOT NULL) LIMIT 1""",
                (run_id, queue["position"]),
            ).fetchone()
            if blocked:
                return False
            reservations = self._conn.execute(
                """SELECT COUNT(*) AS devices FROM run_targets WHERE run_id=?
                   OR run_id IN (SELECT run_id FROM run_dispatch_owners) GROUP BY run_id""", (run_id,),
            )
            if sum(min(row["devices"], workers_per_run) for row in reservations) > owner_budget:
                return False
            if not self._conn.execute("DELETE FROM run_dispatch_queue WHERE run_id=?", (run_id,)).rowcount:
                return False
            self._conn.execute("INSERT INTO run_dispatch_owners(run_id) VALUES (?)", (run_id,))
            self._conn.execute("UPDATE runs SET status='running' WHERE run_id=?", (run_id,))
            return True

    def interrupt_queued_run(self, run_id: str) -> None:
        """Resolve a queued run whose submitting worker owns no lease."""
        with self._lock, self._conn:
            self._finish_queued_run(run_id, "failed", "RUN_INTERRUPTED")

    def _finish_queued_run(self, run_id: str, status: str, code: str | None) -> bool:
        if not self._conn.execute("DELETE FROM run_dispatch_queue WHERE run_id=?", (run_id,)).rowcount:
            return False
        self._settle_pending_targets(run_id, status, code)
        self._conn.execute("UPDATE runs SET status=? WHERE run_id=?", (status, run_id))
        return True

    def request_cancel(self, run_id: str) -> bool | None:
        """Record cancellation for an active run. Return None for an unknown run."""
        with self._lock, self._conn:
            if self._finish_queued_run(run_id, "cancelled", None):
                return True
            changed = self._conn.execute(
                """INSERT OR IGNORE INTO run_cancel_requests(run_id)
                   SELECT run_id FROM runs WHERE run_id=? AND status IN ('queued','running')""",
                (run_id,),
            )
            if changed.rowcount:
                return True
            row = self._conn.execute("SELECT status FROM runs WHERE run_id=?", (run_id,)).fetchone()
            return None if row is None else row["status"] in {"queued", "running"}

    def cancellation_requested(self, run_id: str) -> bool:
        with self._lock:
            return self._conn.execute(
                "SELECT 1 FROM run_cancel_requests WHERE run_id=?", (run_id,),
            ).fetchone() is not None

    def has_unsettled_settings_input(self, device_id: str) -> bool:
        with self._lock:
            event = self._conn.execute(
                """SELECT step_id, code FROM run_events
                   WHERE device_id=? AND step_id IN ('settings_intent','settings_open','settings_reconciled')
                   ORDER BY cursor DESC LIMIT 1""",
                (device_id,),
            ).fetchone()
        return event is not None and (
            event["step_id"] == "settings_intent" or event["code"] == "INPUT_OUTCOME_UNKNOWN"
        )

    def record_step(self, run_id: str, device_id: str, step: dict[str, Any]) -> None:
        """Persist the outcome of a completed read-only step as progress."""
        step_id, status, code = step.get("id"), step.get("status"), step.get("code")
        if not isinstance(step_id, str) or not _EVENT_ID.fullmatch(step_id):
            raise ValueError("Invalid step identifier")
        if status not in {"succeeded", "failed", "skipped"}:
            raise ValueError("Invalid step status")
        with self._lock, self._conn:
            changed = self._conn.execute(
                """UPDATE run_targets SET status='running'
                   WHERE run_id=? AND device_id=? AND status IN ('queued', 'running')""",
                (run_id, device_id),
            )
            if changed.rowcount != 1:
                raise ValueError("Step does not belong to an active target")
            self._conn.execute("UPDATE runs SET status='running' WHERE run_id=? AND status='queued'", (run_id,))
            self._append_event(run_id, device_id, step_id, status, code)

    def _append_event(self, run_id: str, device_id: str, step_id: str | None, status: str, code: object) -> None:
        safe_code = code if isinstance(code, str) and _EVENT_CODE.fullmatch(code) else None
        self._conn.execute(
            "INSERT INTO run_events(run_id,device_id,step_id,status,code,created_at) VALUES(?,?,?,?,?,?)",
            (run_id, device_id, step_id, status, safe_code, int(time.time() * 1000)),
        )

    def record_target(self, run_id: str, device_id: str, result: dict[str, Any]) -> None:
        """Record a terminal result for one target device.

        Identical replays are a no-op. A conflicting update raises ValueError.
        Unknown result keys raise ValueError.
        If result contains device_id and it differs from the target, raises ValueError.
        """
        self._validate_result(result)

        status = result.get("status")
        if not isinstance(status, str) or status not in _TERMINAL_STATUSES:
            raise ValueError(
                f"result.status must be one of {sorted(_TERMINAL_STATUSES)}, got {status!r}"
            )

        # Reject mismatched device_id in result payload
        if "device_id" in result and result["device_id"] != device_id:
            raise ValueError(
                f"result.device_id {result['device_id']!r} does not match target device_id {device_id!r}"
            )

        result_json = json.dumps(result, sort_keys=True)

        with self._lock:
            self._conn.execute("BEGIN IMMEDIATE")
            try:
                cur = self._conn.execute(
                    "SELECT status, result FROM run_targets WHERE run_id=? AND device_id=?",
                    (run_id, device_id),
                )
                row = cur.fetchone()
                if row is None:
                    raise ValueError(
                        f"device_id {device_id!r} is not a target of run {run_id!r}"
                    )

                existing_status = row["status"]
                existing_result = row["result"]

                if existing_status in _TERMINAL_STATUSES:
                    # Already terminal — allow identical replay, reject conflict
                    if existing_result == result_json:
                        self._conn.execute("COMMIT")
                        return  # no-op
                    raise ValueError(
                        f"target {device_id!r} already has a terminal result that differs"
                    )

                self._conn.execute(
                    "UPDATE run_targets SET status=?, result=? WHERE run_id=? AND device_id=?",
                    (status, result_json, run_id, device_id),
                )

                self._append_event(run_id, device_id, None, status, result.get("code"))

                # Recompute aggregate run status
                tcur = self._conn.execute(
                    "SELECT status FROM run_targets WHERE run_id=?",
                    (run_id,),
                )
                all_rows = tcur.fetchall()
                new_run_status = self._compute_run_status(all_rows)
                self._conn.execute(
                    "UPDATE runs SET status=? WHERE run_id=?",
                    (new_run_status, run_id),
                )
                if new_run_status not in {"queued", "running"}:
                    self._conn.execute("DELETE FROM run_cancel_requests WHERE run_id=?", (run_id,))
                self._conn.execute("COMMIT")
            except Exception:
                self._conn.execute("ROLLBACK")
                raise

    def recover_interrupted_readiness(self) -> None:
        """Совместимая точка восстановления для существующего GUI."""
        self.recover_interrupted_runs()

    def recover_interrupted_runs(self, *, dispatch_owner: str | None = None) -> None:
        """Завершить цели известных USB-сценариев под блокировкой писателя."""
        scenario_ids = tuple(SCENARIOS)
        placeholders = ", ".join("?" for _ in scenario_ids)
        with self._lock:
            self._conn.execute("BEGIN IMMEDIATE")
            try:
                runs = self._conn.execute(
                    f"SELECT run_id FROM runs WHERE scenario IN ({placeholders}) "
                    "AND status IN ('queued', 'running') "
                    "AND run_id NOT IN (SELECT run_id FROM run_dispatch_queue) "
                    "AND (run_id=? OR (? IS NULL AND run_id NOT IN (SELECT run_id FROM run_dispatch_owners)))",
                    (*scenario_ids, dispatch_owner, dispatch_owner),
                ).fetchall()
                for run in runs:
                    run_id = run["run_id"]
                    self._settle_pending_targets(run_id, "failed", "RUN_INTERRUPTED")
                    targets = self._conn.execute(
                        "SELECT status FROM run_targets WHERE run_id=?", (run_id,),
                    ).fetchall()
                    self._conn.execute(
                        "UPDATE runs SET status=? WHERE run_id=?",
                        (self._compute_run_status(targets), run_id),
                    )
                    self._conn.execute("DELETE FROM run_cancel_requests WHERE run_id=?", (run_id,))
                if dispatch_owner is not None:
                    self._conn.execute("DELETE FROM run_dispatch_owners WHERE run_id=?", (dispatch_owner,))
                self._conn.commit()
            except BaseException:
                self._conn.rollback()
                raise

    def _settle_pending_targets(self, run_id: str, status: str, code: str | None) -> None:
        result = {"status": status, "safe_retry": True}
        if code is not None:
            result["code"] = code
        self._conn.execute(
            """INSERT INTO run_events(run_id,device_id,status,code,created_at)
               SELECT run_id,device_id,?,?,? FROM run_targets
               WHERE run_id=? AND status IN ('queued','running')""",
            (status, code, int(time.time() * 1000), run_id),
        )
        self._conn.execute(
            "UPDATE run_targets SET status=?, result=? WHERE run_id=? AND status IN ('queued','running')",
            (status, json.dumps(result, sort_keys=True), run_id),
        )

    def get_run(self, run_id: str) -> dict[str, Any] | None:
        """Return the full run snapshot or None if not found."""
        with self._lock:
            # Use a deferred transaction for a consistent read snapshot
            self._conn.execute("BEGIN")
            try:
                cur = self._conn.execute(
                    "SELECT r.*, v.version, s.transport_ids, p.execution_plan FROM runs r"
                    " LEFT JOIN run_scenario_versions v USING (run_id)"
                    " LEFT JOIN run_transport_scopes s USING (run_id)"
                    " LEFT JOIN run_execution_plans p USING (run_id) WHERE r.run_id=?",
                    (run_id,),
                )
                run_row = cur.fetchone()
                if run_row is None:
                    self._conn.execute("COMMIT")
                    return None

                tcur = self._conn.execute(
                    "SELECT device_id, status, result FROM run_targets"
                    " WHERE run_id=? ORDER BY ord",
                    (run_id,),
                )
                target_rows = tcur.fetchall()
                ongoing_steps = {
                    row["device_id"]: {"id": row["step_id"], "status": row["status"], "code": row["code"]}
                    for row in self._conn.execute(
                        """SELECT e.device_id, e.step_id, e.status, e.code
                           FROM run_events e JOIN run_targets t USING (run_id, device_id)
                           WHERE e.run_id=? AND e.step_id IS NOT NULL AND t.status='running'
                           ORDER BY e.cursor""",
                        (run_id,),
                    )
                } if run_row["status"] == "running" else {}
                self._conn.execute("COMMIT")
            except Exception:
                self._conn.execute("ROLLBACK")
                raise

        targets = []
        for tr in target_rows:
            t: dict[str, Any] = {
                "device_id": tr["device_id"],
                "status": tr["status"],
            }
            if tr["result"] is not None:
                t["result"] = json.loads(tr["result"])
            if tr["device_id"] in ongoing_steps:
                t["progress"] = ongoing_steps[tr["device_id"]]
            targets.append(t)

        return {
            "schema_version": SCHEMA_VERSION,
            "run_id": run_row["run_id"],
            "scenario": run_row["scenario"],
            **({"scenario_version": run_row["version"]} if run_row["version"] else {}),
            **({"transport_ids": json.loads(run_row["transport_ids"])} if run_row["transport_ids"] else {}),
            **({"execution_plan": json.loads(run_row["execution_plan"])} if run_row["execution_plan"] else {}),
            "request_id": run_row["request_id"],
            "params": read_report_params(run_row["scenario"], run_row["params"]),
            "parent_run_id": run_row["parent_run_id"],
            "status": run_row["status"],
            "created_at": run_row["created_at"],
            "targets": targets,
        }

    def close(self) -> None:
        self._conn.close()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()
