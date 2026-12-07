"""Read persisted script reports without opening the journal for writes."""

from __future__ import annotations

from contextlib import closing, contextmanager
import json
from pathlib import Path
import sqlite3

from desktop.run_store import SCHEMA_VERSION, read_report_params


class RunHistoryError(Exception):
    """An existing journal could not be read."""


@contextmanager
def _read(path: str | Path):
    try:
        database = Path(path).expanduser().resolve()
        database.stat()
    except FileNotFoundError:
        yield None
        return
    except OSError as exc:
        raise RunHistoryError(str(exc)) from exc

    try:
        with closing(sqlite3.connect(f"{database.as_uri()}?mode=ro", uri=True, timeout=1)) as conn:
            conn.row_factory = sqlite3.Row
            conn.execute("BEGIN")
            version = conn.execute(
                "SELECT value FROM schema_meta WHERE key='schema_version'"
            ).fetchone()
            if version is None or version["value"] != str(SCHEMA_VERSION):
                raise RunHistoryError("Версия журнала запусков не поддерживается.")
            yield conn
    except (sqlite3.Error, json.JSONDecodeError, TypeError) as exc:
        raise RunHistoryError(str(exc)) from exc


def list_runs(
    path: str | Path, *, limit: int = 50, before: tuple[int, str] | None = None,
) -> list[dict]:
    """Return newest runs first, using the last (created_at, run_id) as cursor."""
    if type(limit) is not int or not 1 <= limit <= 100:
        raise ValueError("limit must be an integer between 1 and 100")
    with _read(path) as conn:
        if conn is None:
            return []
        cursor = "" if before is None else "WHERE (r.created_at, r.run_id) < (?, ?)"
        params = (limit,) if before is None else (*before, limit)
        rows = conn.execute(
            f"""SELECT r.run_id, r.scenario, r.status, r.created_at, r.parent_run_id,
                       (SELECT COUNT(*) FROM run_targets WHERE run_id = r.run_id) AS target_count
                FROM runs r {cursor}
                ORDER BY r.created_at DESC, r.run_id DESC LIMIT ?""",
            params,
        )
        return [dict(row) for row in rows]


def list_scenario_activity(path: str | Path, *, plan_accounts: set[str]) -> tuple[list[dict], dict]:
    """List all live executions and the latest report for each visible account and phone."""
    with _read(path) as conn:
        if conn is None:
            return [], {}
        live = {}
        for row in conn.execute("""
            SELECT r.run_id, r.scenario, r.status, r.created_at, t.device_id, t.status AS target_status,
                   CASE WHEN r.scenario='google_warmup' AND json_valid(r.params)
                        THEN json_extract(r.params, '$.account_entry_id') END AS account_entry_id
            FROM runs r JOIN run_targets t USING (run_id)
            WHERE r.status IN ('queued', 'running')
            ORDER BY r.created_at DESC, r.run_id DESC, t.ord
        """):
            run = live.setdefault(row['run_id'], {
                'run_id': row['run_id'], 'scenario': row['scenario'], 'status': row['status'],
                'created_at': row['created_at'], 'account_entry_id': row['account_entry_id'],
                'devices': [], 'targets_finished': 0,
            })
            run['devices'].append(row['device_id'])
            if row['target_status'] in {'succeeded', 'failed', 'cancelled'}:
                run['targets_finished'] += 1
        for run in live.values():
            run['devices'] = tuple(run['devices'])
        latest = {}
        if plan_accounts:
            for row in conn.execute("""
                WITH reports AS (
                    SELECT r.run_id, r.status, r.created_at, t.device_id,
                           CASE WHEN json_valid(r.params) THEN json_extract(r.params, '$.account_entry_id') END AS account,
                           CASE WHEN json_valid(t.result) THEN json_extract(t.result, '$.code') END AS code
                    FROM runs r JOIN run_targets t USING (run_id)
                    WHERE r.scenario='google_warmup'
                )
                SELECT run_id, status, created_at, device_id, account, code FROM (
                    SELECT *, ROW_NUMBER() OVER (
                        PARTITION BY account, device_id ORDER BY created_at DESC, run_id DESC
                    ) AS rank FROM reports WHERE account IN (SELECT value FROM json_each(?))
                ) WHERE rank=1
            """, (json.dumps(sorted(plan_accounts)),)):
                latest[(row['account'], row['device_id'])] = dict(row)
        return list(live.values()), latest


def get_run(path: str | Path, run_id: str) -> dict | None:
    """Return the run and its ordered targets from one SQLite snapshot."""
    with _read(path) as conn:
        if conn is None:
            return None
        row = conn.execute(
            """SELECT run_id, scenario, request_id, params, parent_run_id, status, created_at
               FROM runs WHERE run_id = ?""",
            (run_id,),
        ).fetchone()
        if row is None:
            return None
        report = dict(row)
        report["schema_version"] = SCHEMA_VERSION
        report["params"] = read_report_params(row["scenario"], row["params"])
        if conn.execute(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='run_scenario_versions'"
        ).fetchone():
            version = conn.execute(
                "SELECT version FROM run_scenario_versions WHERE run_id=?", (run_id,),
            ).fetchone()
            if version is not None:
                report["scenario_version"] = version["version"]
        if conn.execute(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='run_transport_scopes'"
        ).fetchone():
            scope = conn.execute("SELECT transport_ids FROM run_transport_scopes WHERE run_id=?", (run_id,)).fetchone()
            if scope is not None:
                report["transport_ids"] = json.loads(scope["transport_ids"])
        if conn.execute(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='run_execution_plans'"
        ).fetchone():
            plan = conn.execute("SELECT execution_plan FROM run_execution_plans WHERE run_id=?", (run_id,)).fetchone()
            if plan is not None:
                report["execution_plan"] = json.loads(plan["execution_plan"])
        progress = {}
        if row["status"] == "running" and conn.execute(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='run_events'"
        ).fetchone():
            progress = {
                step["device_id"]: {"id": step["step_id"], "status": step["status"], "code": step["code"]}
                for step in conn.execute(
                    """SELECT e.device_id, e.step_id, e.status, e.code
                       FROM run_events e JOIN run_targets t USING (run_id, device_id)
                       WHERE e.run_id=? AND e.step_id IS NOT NULL AND t.status='running'
                       ORDER BY e.cursor""",
                    (run_id,),
                )
            }
        targets = []
        for target in conn.execute(
            "SELECT device_id, status, result FROM run_targets WHERE run_id = ? ORDER BY ord",
            (run_id,),
        ):
            entry = dict(target)
            result = entry.pop("result")
            if result is not None:
                entry["result"] = json.loads(result)
            if entry["device_id"] in progress:
                entry["progress"] = progress[entry["device_id"]]
            targets.append(entry)
        report["targets"] = targets
        return report


def get_run_events(path: str | Path, run_id: str, *, after: int = 0, limit: int = 100) -> dict | None:
    """Read one page of events and the run state in the same SQLite snapshot."""
    if type(after) is not int or not 0 <= after < 2**63:
        raise ValueError("after must be a non-negative SQLite cursor")
    if type(limit) is not int or not 1 <= limit <= 100:
        raise ValueError("limit must be an integer between 1 and 100")
    with _read(path) as conn:
        if conn is None:
            return None
        run = conn.execute("SELECT status FROM runs WHERE run_id=?", (run_id,)).fetchone()
        if run is None:
            return None
        events = []
        if conn.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='run_events'").fetchone():
            events = [dict(row) for row in conn.execute(
                """SELECT cursor, device_id, step_id, status, code, created_at
                   FROM run_events WHERE run_id=? AND cursor>? ORDER BY cursor LIMIT ?""",
                (run_id, after, limit),
            )]
        return {
            "run_id": run_id, "status": run["status"], "events": events,
            "next_cursor": events[-1]["cursor"] if events else after,
        }
