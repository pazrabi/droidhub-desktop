//! SQLite journal for independent native runs.
//!
//! The database layout is schema version 1 from `desktop/run_store.py`, so the
//! existing read-only consumers (`run_store.py` and `history.rs`) can read the
//! rows written here without migrations or extra files. All mutations run in
//! explicit `BEGIN IMMEDIATE` transactions; callers serialize writers with
//! their external lock.

use rusqlite::{
    params, Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior,
};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SCHEMA_VERSION: &str = "1";
pub const TARGET_WORKERS: usize = 2;
pub const OWNER_BUDGET: usize = 28;
const SQLITE_TIMEOUT: Duration = Duration::from_secs(5);
const TERMINAL_STATUSES: [&str; 3] = ["succeeded", "failed", "cancelled"];
const ALLOWED_RESULT_FIELDS: [&str; 9] = [
    "status",
    "step",
    "code",
    "last_ok_step",
    "safe_retry",
    "route",
    "steps",
    "battery",
    "device_id",
];

const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS schema_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS runs (
    run_id        TEXT PRIMARY KEY,
    scenario      TEXT NOT NULL,
    request_id    TEXT NOT NULL UNIQUE,
    params        TEXT NOT NULL,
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
    ord       INTEGER NOT NULL,
    status    TEXT NOT NULL DEFAULT 'queued',
    result    TEXT,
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
"#;

/// Persistent journal for independent native runs.
pub struct Journal {
    conn: Connection,
}

/// A pre-input-journal installation can have an interrupted Settings launch
/// recorded only in run_events. Never migrate the old DB while checking it.
pub(crate) fn unsettled_settings(dir: &Path, serial: &str) -> rusqlite::Result<bool> {
    let mut latest = None;
    for name in ["script-runs.sqlite3", "native-runs.sqlite3"] {
        let path = dir.join(name);
        if !path
            .try_exists()
            .map_err(|_| invalid("journal unavailable"))?
        {
            continue;
        }
        let db = Journal::existing(&path, false)?;
        let event=db.conn.query_row(
            "SELECT created_at,step_id,code FROM run_events WHERE device_id=? AND ((step_id='settings_intent' AND status='succeeded') OR (step_id IN ('settings_open','settings_reconciled') AND (status='succeeded' OR code='INPUT_OUTCOME_UNKNOWN'))) ORDER BY cursor DESC LIMIT 1",
            [serial],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?))).optional()?;
        if let Some((at, step, code)) = event {
            let unknown =
                step == "settings_intent" || code.as_deref() == Some("INPUT_OUTCOME_UNKNOWN");
            if latest.is_none_or(|(time, _)| at >= time) {
                latest = Some((at, unknown));
            }
        }
    }
    Ok(latest.is_some_and(|(_, unknown)| unknown))
}

/// A stored flag cannot override a lost USB session or an unconfirmed input,
/// even when a different failure was recorded as the primary error.
pub fn retry_allowed(result: &Value, serial: &str, status: &str) -> bool {
    fn safe_code(v: &Value) -> bool {
        v.is_null()
            || v.as_str()
                .is_some_and(|s| !matches!(s, "USB_SESSION_CHANGED" | "INPUT_OUTCOME_UNKNOWN"))
    }
    matches!(status, "failed" | "cancelled")
        && result["safe_retry"] == true
        && result.get("device_id").is_none_or(|v| v == serial)
        && result.get("status").is_none_or(|v| v == status)
        && safe_code(&result["code"])
        && result.get("steps").is_none_or(|steps| {
            steps.as_array().is_some_and(|items| {
                items
                    .iter()
                    .all(|step| step.is_object() && safe_code(&step["code"]))
            })
        })
}

/// Construct a one-device retry from the original journal, without accepting
/// replacement parameters or a replacement transport from the caller.
pub fn retry_request(conn: &Connection, parent: &str, serial: &str) -> rusqlite::Result<Value> {
    let (scenario, version, params, scope, result, status): (
        String,
        String,
        String,
        String,
        String,
        String,
    ) = conn.query_row(
        "SELECT r.scenario,v.version,r.params,s.transport_ids,t.result,t.status
         FROM runs r JOIN run_scenario_versions v USING(run_id)
         JOIN run_transport_scopes s USING(run_id) JOIN run_targets t USING(run_id)
         WHERE r.run_id=?1 AND t.device_id=?2 AND t.status IN ('failed','cancelled')
         AND r.status IN ('failed','cancelled','partial')",
        params![parent, serial],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )?;
    let parse =
        |raw: &str| serde_json::from_str::<Value>(raw).map_err(|_| invalid("invalid saved data"));
    let result = parse(&result)?;
    let scope = parse(&scope)?;
    let tid = scope[serial]
        .as_str()
        .filter(|v| is_transport_id(v))
        .ok_or_else(|| invalid("missing transport"))?;
    if !retry_allowed(&result, serial, &status) {
        return Err(invalid("retry not allowed"));
    }
    Ok(
        serde_json::json!({"scenario":scenario,"version":version,"params":parse(&params)?,
        "parent_run_id":parent,"bindings":{(serial):tid}}),
    )
}

impl Journal {
    /// Existing journals only. A CLI lookup or cancellation must not migrate
    /// an unrelated database or recreate a file removed after a path check.
    pub(crate) fn existing(path: &Path, writable: bool) -> rusqlite::Result<Self> {
        let flags = if writable {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(SQLITE_TIMEOUT)?;
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")?;
        let version: String = conn.query_row(
            "SELECT value FROM schema_meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )?;
        if version != SCHEMA_VERSION {
            return Err(invalid("unsupported journal version"));
        }
        Ok(Self { conn })
    }

    /// Open (or create) a schema v1 journal at `path`.
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(SQLITE_TIMEOUT)?;
        enable_wal(&conn)?;
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;
        conn.execute_batch(DDL)?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_meta(key,value) VALUES('schema_version',?1)",
            params![SCHEMA_VERSION],
        )?;
        let stored: String = conn.query_row(
            "SELECT value FROM schema_meta WHERE key='schema_version'",
            [],
            |row| row.get(0),
        )?;
        if stored != SCHEMA_VERSION {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                Some(format!(
                    "Unsupported schema version {stored}; expected {SCHEMA_VERSION}"
                )),
            ));
        }
        Ok(Self { conn })
    }

    fn transaction(&self) -> rusqlite::Result<Transaction<'_>> {
        Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
    }

    /// Start a native run. `req` must contain `scenario`, `version`, `params`
    /// and `bindings` (a map of target serial to ADB transport_id).
    pub fn begin(&self, id: &str, req: &Value) -> rusqlite::Result<()> {
        self.create(id, req, false, false)
    }
    pub fn enqueue(&self, id: &str, req: &Value) -> rusqlite::Result<()> {
        self.create(id, req, true, false)
    }
    // CLI request keys are separate from generated run IDs and GUI retries.
    // The UNIQUE index on runs.request_id also arbitrates concurrent callers.
    pub fn previous_request(&self, req: &Value) -> rusqlite::Result<Option<String>> {
        let Some(key) = cli_key(req)? else {
            return Ok(None);
        };
        let mut stmt = self.conn.prepare(
            "SELECT r.run_id,r.scenario,r.params,v.version,t.transport_ids
            FROM runs r LEFT JOIN run_scenario_versions v USING(run_id)
            LEFT JOIN run_transport_scopes t USING(run_id) WHERE r.request_id=?1",
        )?;
        let mut rows = stmt.query([key])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        if req["scenario"] != row.get::<_, String>(1)?
            || python_json(&req["params"]) != row.get::<_, String>(2)?
            || req["version"] != row.get::<_, String>(3)?
            || python_json(&req["bindings"]) != row.get::<_, String>(4)?
        {
            return Err(invalid("request id already used for a different operation"));
        }
        row.get(0).map(Some)
    }
    /// Only a read-only pilot may record a missing device without a transport.
    /// This path creates no queue entry or retryable scenario version.
    pub(crate) fn begin_observation(&self, id: &str, bindings: &Value) -> rusqlite::Result<()> {
        self.create(id,&serde_json::json!({"scenario":"usb_diagnostics","params":{"check_frame":false},"bindings":bindings}),false,true)
    }
    fn create(&self, id: &str, req: &Value, queued: bool, observing: bool) -> rusqlite::Result<()> {
        if id.trim().is_empty() {
            return Err(invalid("run id must not be empty"));
        }
        let request = req
            .as_object()
            .ok_or_else(|| invalid("request must be a JSON object"))?;
        let scenario = request
            .get("scenario")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| invalid("request.scenario must be a non-empty string"))?;
        let version = match request.get("version") {
            Some(Value::String(value)) if !value.is_empty() => Some(value.as_str()),
            Some(Value::Null) | None => None,
            _ => return Err(invalid("request.version must be a non-empty string")),
        };
        let params_value = match request.get("params") {
            Some(Value::Object(map)) => Value::Object(map.clone()),
            Some(Value::Null) | None => return Err(invalid("request.params must be an object")),
            _ => return Err(invalid("request.params must be an object")),
        };
        let bindings = request
            .get("bindings")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("request.bindings must be an object"))?;
        if bindings.is_empty() {
            return Err(invalid("request.bindings must not be empty"));
        }

        let mut targets = Vec::with_capacity(bindings.len());
        let mut transports = HashSet::new();
        for (serial, transport) in bindings {
            if serial.trim().is_empty() {
                return Err(invalid("target serial must not be empty"));
            }
            if observing && transport.is_null() {
                targets.push(serial.as_str());
                continue;
            }
            let transport = transport
                .as_str()
                .ok_or_else(|| invalid("transport_id must be a string"))?;
            if !is_transport_id(transport) {
                return Err(invalid("transport_id must be a positive decimal integer"));
            }
            if !transports.insert(transport) {
                return Err(invalid("transport_id values must be unique"));
            }
            targets.push(serial.as_str());
        }

        let params_json = python_json(&params_value);
        let scope_json = python_json(&Value::Object(bindings.clone()));
        let created_at = now_ms();

        let tx = self.transaction()?;
        let parent = match request.get("parent_run_id") {
            None => None,
            Some(value) => {
                let parent = value.as_str().ok_or_else(|| invalid("invalid parent"))?;
                let saved = retry_request(&tx, parent, targets[0])?;
                if ["scenario", "version", "params", "bindings"]
                    .iter()
                    .any(|key| saved[*key] != req[*key])
                {
                    return Err(invalid("retry does not match the saved run"));
                }
                Some(parent)
            }
        };
        tx.execute(
            "INSERT INTO runs(run_id,scenario,request_id,params,parent_run_id,status,created_at)
             VALUES(?1,?2,?3,?4,?7,?5,?6)",
            params![
                id,
                scenario,
                if queued {
                    cli_key(req)?.unwrap_or_else(|| id.to_owned())
                } else {
                    id.to_owned()
                },
                params_json,
                if queued { "queued" } else { "running" },
                created_at,
                parent
            ],
        )?;
        if queued {
            tx.execute("INSERT INTO run_dispatch_queue(run_id) VALUES(?1)", [id])?;
        }
        if let Some(version) = version {
            tx.execute(
                "INSERT INTO run_scenario_versions(run_id,version) VALUES(?1,?2)",
                params![id, version],
            )?;
        }
        tx.execute(
            "INSERT INTO run_transport_scopes(run_id,transport_ids) VALUES(?1,?2)",
            params![id, scope_json],
        )?;
        // Exclusions describe the preflight only. They must never become USB targets.
        validate_exclusions(req)?;
        let excluded: Vec<_> = req
            .get("excluded")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(device_id, reason)| serde_json::json!({"device_id":device_id,"reason":reason}))
            .collect();
        tx.execute(
            "INSERT INTO run_execution_plans(run_id,execution_plan) VALUES(?1,?2)",
            params![
                id,
                python_json(&serde_json::json!({"route":"usb","excluded":excluded}))
            ],
        )?;
        for (ord, serial) in targets.iter().enumerate() {
            tx.execute(
                "INSERT INTO run_targets(run_id,device_id,ord,status) VALUES(?1,?2,?3,'queued')",
                params![id, serial, ord as i64],
            )?;
        }
        tx.commit()
    }

    pub fn managed_runs(&self) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT run_id FROM run_dispatch_queue UNION SELECT run_id FROM run_dispatch_owners",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect()
    }

    /// Earlier waiters only block overlapping device sets. Check the budget
    /// and reserve all targets in the same writer transaction.
    pub fn admit(&self, id: &str) -> rusqlite::Result<bool> {
        let tx = self.transaction()?;
        let Some(position) = tx
            .query_row(
                "SELECT position FROM run_dispatch_queue WHERE run_id=?1",
                [id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok(false);
        };
        let blocked: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM run_targets t JOIN run_targets other USING(device_id)
             LEFT JOIN run_dispatch_queue q ON q.run_id=other.run_id
             LEFT JOIN run_dispatch_owners o ON o.run_id=other.run_id
             WHERE t.run_id=?1 AND (q.position<?2 OR o.run_id IS NOT NULL))",
            params![id, position],
            |r| r.get(0),
        )?;
        if blocked {
            return Ok(false);
        }
        let slots:usize=tx.query_row(
            "SELECT SUM(min(n,?2)) FROM (SELECT count(*) n FROM run_targets
             WHERE run_id=?1 OR run_id IN (SELECT run_id FROM run_dispatch_owners) GROUP BY run_id)",
             params![id,TARGET_WORKERS],|r|r.get(0))?;
        if slots > OWNER_BUDGET {
            return Ok(false);
        }
        tx.execute("DELETE FROM run_dispatch_queue WHERE run_id=?1", [id])?;
        tx.execute("INSERT INTO run_dispatch_owners(run_id) VALUES(?1)", [id])?;
        if tx.execute(
            "UPDATE runs SET status='running' WHERE run_id=?1 AND status='queued'",
            [id],
        )? != 1
        {
            return Err(invalid("unexpected queue state"));
        }
        tx.commit()?;
        Ok(true)
    }

    pub fn invalidate_waiter(&self, id: &str) -> rusqlite::Result<()> {
        let tx = self.transaction()?;
        if tx.execute("DELETE FROM run_dispatch_queue WHERE run_id=?1", [id])? == 1 {
            settle_pending_targets(&tx, id, "failed", Some("USB_SESSION_CHANGED"))?;
            tx.execute("UPDATE runs SET status='failed' WHERE run_id=?1", [id])?;
        }
        tx.commit()
    }

    /// Persist only the progress fields exposed by the legacy events API.
    /// No probe payload, Android window title or raw device output belongs here.
    pub(crate) fn progress(&self, id: &str, serial: &str, steps: &[Value]) -> rusqlite::Result<()> {
        if steps.is_empty() {
            return Ok(());
        }
        let tx = self.transaction()?;
        if tx.execute("UPDATE run_targets SET status='running' WHERE run_id=?1 AND device_id=?2 AND status IN ('queued','running')",params![id,serial])?!=1{
            return Err(invalid("inactive progress target"));
        }
        tx.execute(
            "UPDATE runs SET status='running' WHERE run_id=? AND status='queued'",
            [id],
        )?;
        for step in steps {
            let name = step["id"]
                .as_str()
                .filter(|v| {
                    !v.is_empty()
                        && v.len() <= 64
                        && v.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                })
                .ok_or_else(|| invalid("invalid progress step"))?;
            let status = step["status"]
                .as_str()
                .filter(|v| matches!(*v, "succeeded" | "failed" | "skipped"))
                .ok_or_else(|| invalid("invalid progress status"))?;
            let code = step["code"].as_str().filter(|v| is_event_code(v));
            tx.execute("INSERT INTO run_events(run_id,device_id,step_id,status,code,created_at) VALUES(?,?,?,?,?,?)",params![id,serial,name,status,code,now_ms()])?;
        }
        tx.commit()
    }

    /// Record a terminal result for one target and append its event.
    pub fn record(&self, id: &str, serial: &str, result: &Value) -> rusqlite::Result<()> {
        let result_obj = result
            .as_object()
            .ok_or_else(|| invalid("result must be a JSON object"))?;
        for key in result_obj.keys() {
            if !ALLOWED_RESULT_FIELDS.contains(&key.as_str()) {
                return Err(invalid(format!("Unknown result key: {key}")));
            }
        }
        let status = result_obj
            .get("status")
            .and_then(Value::as_str)
            .filter(|status| is_terminal(status))
            .ok_or_else(|| invalid("result.status must be a terminal status"))?;
        if let Some(device_id) = result_obj.get("device_id") {
            if device_id.as_str() != Some(serial) {
                return Err(invalid("result.device_id does not match target serial"));
            }
        }

        let result_json = python_json(result);
        let event_code = result_obj
            .get("code")
            .and_then(Value::as_str)
            .filter(|code| is_event_code(code));

        let tx = self.transaction()?;
        let existing: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT status,result FROM run_targets WHERE run_id=?1 AND device_id=?2",
                params![id, serial],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((existing_status, existing_result)) = existing else {
            return Err(invalid(format!(
                "device_id {serial:?} is not a target of run {id:?}"
            )));
        };
        if is_terminal(&existing_status) {
            if existing_result.as_deref() == Some(result_json.as_str()) {
                tx.commit()?;
                return Ok(());
            }
            return Err(invalid(format!(
                "target {serial:?} already has a different terminal result"
            )));
        }

        tx.execute(
            "UPDATE run_targets SET status=?1,result=?2 WHERE run_id=?3 AND device_id=?4",
            params![status, result_json, id, serial],
        )?;
        tx.execute(
            "INSERT INTO run_events(run_id,device_id,step_id,status,code,created_at)
             VALUES(?1,?2,NULL,?3,?4,?5)",
            params![id, serial, status, event_code, now_ms()],
        )?;
        let run_status = compute_run_status(&tx, id)?;
        tx.execute(
            "UPDATE runs SET status=?1 WHERE run_id=?2",
            params![run_status, id],
        )?;
        if !is_active(&run_status) {
            tx.execute(
                "DELETE FROM run_cancel_requests WHERE run_id=?1",
                params![id],
            )?;
        }
        tx.commit()
    }

    /// Settle any unfinished targets as interrupted, finalize the run status
    /// using the same aggregation rules as `desktop/run_store.py`, and return
    /// the resulting overall status.
    pub fn finish(&self, id: &str) -> rusqlite::Result<String> {
        let tx = self.transaction()?;
        let exists: Option<String> = tx
            .query_row(
                "SELECT status FROM runs WHERE run_id=?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(not_found(id));
        }
        settle_pending_targets(&tx, id, "failed", Some("RUN_INTERRUPTED"))?;
        let status = compute_run_status(&tx, id)?;
        tx.execute(
            "UPDATE runs SET status=?1 WHERE run_id=?2",
            params![status, id],
        )?;
        tx.execute(
            "DELETE FROM run_cancel_requests WHERE run_id=?1",
            params![id],
        )?;
        tx.execute("DELETE FROM run_dispatch_queue WHERE run_id=?1", [id])?;
        tx.execute("DELETE FROM run_dispatch_owners WHERE run_id=?1", [id])?;
        tx.commit()?;
        Ok(status)
    }

    /// Read the stored aggregate status of a run.
    pub fn active_native(&self) -> rusqlite::Result<Option<String>> {
        self.conn.query_row("SELECT run_id FROM runs WHERE status IN ('queued','running') AND run_id GLOB 'rust-*' ORDER BY created_at DESC LIMIT 1",[],|row|row.get(0)).optional()
    }

    pub fn status(&self, id: &str) -> rusqlite::Result<String> {
        self.conn.query_row(
            "SELECT status FROM runs WHERE run_id=?1",
            params![id],
            |row| row.get(0),
        )
    }

    /// Request cancellation of an active run. Returns `true` when the run is
    /// active and the cancellation request is recorded.
    pub fn cancel(&self, id: &str) -> rusqlite::Result<bool> {
        let tx = self.transaction()?;
        let status: Option<String> = tx
            .query_row(
                "SELECT status FROM runs WHERE run_id=?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(status) = status else {
            tx.commit()?;
            return Ok(false);
        };
        if !is_active(&status) {
            tx.commit()?;
            return Ok(false);
        }
        if tx.execute("DELETE FROM run_dispatch_queue WHERE run_id=?1", [id])? == 1 {
            settle_pending_targets(&tx, id, "cancelled", None)?;
            tx.execute("UPDATE runs SET status='cancelled' WHERE run_id=?1", [id])?;
            tx.commit()?;
            return Ok(true);
        }
        tx.execute(
            "INSERT OR IGNORE INTO run_cancel_requests(run_id) VALUES(?1)",
            params![id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Whether cancellation was requested for the run.
    pub fn cancelled(&self, id: &str) -> rusqlite::Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM run_cancel_requests WHERE run_id=?1",
                params![id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Settle all abandoned active runs as interrupted.
    ///
    /// Must only be called while holding the external single-writer lock.
    pub fn recover(&self) -> rusqlite::Result<()> {
        let tx = self.transaction()?;
        let run_ids: Vec<String> = {
            let mut statement = tx.prepare(
                "SELECT run_id FROM runs
                 WHERE status IN ('queued','running')
                   AND run_id NOT IN (SELECT run_id FROM run_dispatch_queue)
                   AND run_id NOT IN (SELECT run_id FROM run_dispatch_owners)",
            )?;
            let rows = statement.query_map([], |row| row.get(0))?;
            rows.collect::<rusqlite::Result<Vec<String>>>()?
        };
        for run_id in run_ids {
            settle_pending_targets(&tx, &run_id, "failed", Some("RUN_INTERRUPTED"))?;
            let status = compute_run_status(&tx, &run_id)?;
            tx.execute(
                "UPDATE runs SET status=?1 WHERE run_id=?2",
                params![status, run_id],
            )?;
            tx.execute(
                "DELETE FROM run_cancel_requests WHERE run_id=?1",
                params![run_id],
            )?;
        }
        tx.commit()
    }
}

fn enable_wal(conn: &Connection) -> rusqlite::Result<()> {
    let deadline = Instant::now() + SQLITE_TIMEOUT;
    loop {
        match conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0)) {
            Ok(_) => return Ok(()),
            Err(err)
                if matches!(
                    err.sqlite_error_code(),
                    Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                ) && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => return Err(err),
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

pub fn known_exclusion(reason: &str) -> bool {
    matches!(
        reason,
        "Пауза в опросе USB"
            | "USB отключён"
            | "Телефон не готов или серийный номер неоднозначен"
            | "USB-подключение изменилось"
            | "Конфликт USB-транспорта"
            | "Нет связи"
            | "Подключение изменилось. Выберите телефон заново"
            | "Телефон не готов к запуску по USB"
            | "Скрыто фильтром или поиском"
    )
}

pub(crate) fn validate_exclusions(req: &Value) -> rusqlite::Result<()> {
    let Some(value) = req.get("excluded") else {
        return Ok(());
    };
    let rows = value
        .as_object()
        .ok_or_else(|| invalid("invalid exclusions"))?;
    if rows.len() > 10_000 || req.get("cli_key").is_some() || req.get("parent_run_id").is_some() {
        return Err(invalid("unexpected exclusions"));
    }
    for (serial, reason) in rows {
        if !crate::pilot_usb::local(serial)
            || req["bindings"].get(serial).is_some()
            || !reason.as_str().is_some_and(known_exclusion)
        {
            return Err(invalid("invalid excluded device or reason"));
        }
    }
    Ok(())
}

fn cli_key(req: &Value) -> rusqlite::Result<Option<String>> {
    let Some(value) = req.get("cli_key") else {
        return Ok(None);
    };
    let key = value
        .as_str()
        .filter(|s| {
            (1..=96).contains(&s.len())
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        })
        .ok_or_else(|| invalid("invalid request id"))?;
    if req.get("parent_run_id").is_some() {
        return Err(invalid("unexpected parent"));
    }
    let namespace = if req["scheduled"] == true {
        "schedule"
    } else {
        "cli"
    };
    Ok(Some(format!("{namespace}:{key}")))
}

fn invalid(message: impl Into<String>) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
        Some(message.into()),
    )
}

fn not_found(id: &str) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
        Some(format!("run {id:?} not found")),
    )
}

fn is_terminal(status: &str) -> bool {
    TERMINAL_STATUSES.contains(&status)
}

fn is_active(status: &str) -> bool {
    status == "queued" || status == "running"
}

fn is_transport_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty() && bytes[0] != b'0' && bytes.iter().all(|byte| byte.is_ascii_digit())
}

fn is_event_code(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_uppercase()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_')
}

fn compute_run_status(conn: &Connection, run_id: &str) -> rusqlite::Result<String> {
    let mut statement = conn.prepare("SELECT status FROM run_targets WHERE run_id=?1")?;
    let rows = statement.query_map(params![run_id], |row| row.get::<_, String>(0))?;
    let statuses = rows.collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(aggregate_status(&statuses))
}

fn aggregate_status(statuses: &[String]) -> String {
    let all_terminal = statuses.iter().all(|status| is_terminal(status));
    let any_terminal = statuses.iter().any(|status| is_terminal(status));

    if !any_terminal {
        return if statuses.iter().any(|status| status == "running") {
            "running"
        } else {
            "queued"
        }
        .to_string();
    }
    if !all_terminal {
        return "running".to_string();
    }

    let any_succeeded = statuses.iter().any(|status| status == "succeeded");
    let all_succeeded = statuses.iter().all(|status| status == "succeeded");
    let all_failed = statuses.iter().all(|status| status == "failed");
    let all_cancelled = statuses.iter().all(|status| status == "cancelled");

    if all_succeeded {
        "succeeded"
    } else if all_failed {
        "failed"
    } else if all_cancelled {
        "cancelled"
    } else if any_succeeded {
        "partial"
    } else {
        "failed"
    }
    .to_string()
}

fn settle_pending_targets(
    conn: &Connection,
    run_id: &str,
    status: &str,
    code: Option<&str>,
) -> rusqlite::Result<()> {
    let now = now_ms();
    conn.execute(
        "INSERT INTO run_events(run_id,device_id,step_id,status,code,created_at)
         SELECT run_id,device_id,NULL,?1,?2,?3 FROM run_targets
         WHERE run_id=?4 AND status IN ('queued','running')",
        params![status, code, now, run_id],
    )?;
    let mut result = Map::new();
    result.insert("status".to_string(), Value::String(status.to_string()));
    result.insert(
        "safe_retry".to_string(),
        Value::Bool(code != Some("USB_SESSION_CHANGED")),
    );
    if let Some(code) = code {
        result.insert("code".to_string(), Value::String(code.to_string()));
    }
    let result_json = python_json(&Value::Object(result));
    conn.execute(
        "UPDATE run_targets SET status=?1,result=?2
         WHERE run_id=?3 AND status IN ('queued','running')",
        params![status, result_json, run_id],
    )?;
    Ok(())
}

/// Encode JSON like Python's `json.dumps(..., sort_keys=True)` so snapshots
/// written here compare byte-for-byte with `desktop/run_store.py`.
fn python_json(value: &Value) -> String {
    let mut output = String::new();
    write_json(value, &mut output);
    output
}

fn write_json(value: &Value, output: &mut String) {
    match value {
        Value::Null => output.push_str("null"),
        Value::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
        Value::Number(number) => output.push_str(&number.to_string()),
        Value::String(text) => write_python_string(text, output),
        Value::Array(items) => {
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                write_json(item, output);
            }
            output.push(']');
        }
        Value::Object(map) => {
            output.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    output.push_str(", ");
                }
                write_python_string(key, output);
                output.push_str(": ");
                write_json(&map[*key], output);
            }
            output.push('}');
        }
    }
}

fn write_python_string(text: &str, output: &mut String) {
    output.push('"');
    for character in text.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '\u{08}' => output.push_str("\\b"),
            '\u{0c}' => output.push_str("\\f"),
            ' '..='~' => output.push(character),
            other => {
                let code = other as u32;
                if code <= 0xFFFF {
                    output.push_str(&format!("\\u{code:04x}"));
                } else {
                    let value = code - 0x10000;
                    let high = 0xD800 + (value >> 10);
                    let low = 0xDC00 + (value & 0x3FF);
                    output.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                }
            }
        }
    }
    output.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn open_temp() -> (tempfile::TempDir, Journal) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let journal = Journal::open(&path).unwrap();
        (dir, journal)
    }

    fn request(scenario: &str, bindings: Value) -> Value {
        json!({
            "scenario": scenario,
            "version": "1.0.0",
            "params": {"parallel": 2},
            "bindings": bindings,
        })
    }

    #[test]
    fn retry_flag_does_not_override_identity_or_unsafe_steps() {
        let baseline =
            json!({"status":"failed","device_id":"A","safe_retry":true,"code":"TIMEOUT"});
        assert!(retry_allowed(&baseline, "A", "failed"));
        assert!(!retry_allowed(&baseline, "B", "failed"));
        assert!(!retry_allowed(&baseline, "A", "cancelled"));
        for code in ["INPUT_OUTCOME_UNKNOWN", "USB_SESSION_CHANGED"] {
            let mut r = baseline.clone();
            r["code"] = json!(code);
            assert!(!retry_allowed(&r, "A", "failed"));
            r["code"] = json!("RUN_INTERRUPTED");
            r["steps"] = json!([{"id":"transport","status":"succeeded"},{"id":"control","status":"failed","code":code}]);
            assert!(!retry_allowed(&r, "A", "failed"));
        }
        for malformed in [
            json!({"safe_retry":"true"}),
            json!({"safe_retry":true,"steps":{}}),
            json!({"safe_retry":true,"device_id":null}),
            json!({"safe_retry":true,"steps":[5]}),
        ] {
            assert!(!retry_allowed(&malformed, "A", "failed"));
        }
    }

    fn target_result(status: &str) -> Value {
        json!({
            "status": status,
            "step": "finish",
            "code": "ALL_OK",
            "safe_retry": true,
            "device_id": "SER1",
        })
    }

    #[test]
    fn retries_are_bound_to_terminal_target_and_original_request() {
        let (_dir, j) = open_temp();
        j.begin(
            "base",
            &request("readiness", json!({"SER1":"11","SER2":"12"})),
        )
        .unwrap();
        j.record("base", "SER1", &target_result("failed")).unwrap();
        assert!(retry_request(&j.conn, "base", "SER1").is_err());
        j.record(
            "base",
            "SER2",
            &json!({"status":"cancelled","safe_retry":false}),
        )
        .unwrap();
        j.finish("base").unwrap();
        assert!(retry_request(&j.conn, "base", "SER2").is_err());
        let retry = retry_request(&j.conn, "base", "SER1").unwrap();
        for (field, val) in [
            ("bindings", json!({"SER1":"12"})),
            ("bindings", json!({"SER1":"11","SER2":"12"})),
            ("version", json!("2")),
            ("scenario", json!("other")),
            ("params", json!({})),
            ("parent_run_id", json!("missing")),
        ] {
            let mut altered = retry.clone();
            altered[field] = val;
            assert!(j.begin("child", &altered).is_err());
        }
        j.begin("child", &retry).unwrap();
        assert_eq!(
            j.conn
                .query_row(
                    "SELECT parent_run_id FROM runs WHERE run_id='child'",
                    [],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "base"
        );
    }

    #[test]
    fn overlapping_targets_wait_in_order_while_independent_runs_progress() {
        let (_dir, j) = open_temp();
        for (id, targets) in [
            ("a", json!({"A":"1"})),
            ("ab", json!({"A":"1","B":"2"})),
            ("b", json!({"B":"2"})),
            ("c", json!({"C":"3"})),
        ] {
            j.enqueue(id, &request("readiness", targets)).unwrap();
            assert_eq!(j.status(id).unwrap(), "queued");
        }
        assert!(!j.admit("ab").unwrap());
        assert!(j.admit("a").unwrap());
        assert!(!j.admit("b").unwrap());
        assert!(j.admit("c").unwrap());
        j.recover().unwrap();
        assert_eq!(j.status("c").unwrap(), "running");
        assert!(!j.admit("ab").unwrap());
        assert!(j.cancel("ab").unwrap());
        assert_eq!(j.status("ab").unwrap(), "cancelled");
        assert!(!j.admit("ab").unwrap());
        assert!(j.admit("b").unwrap());
        for id in ["a", "b", "c"] {
            j.finish(id).unwrap();
        }
        assert!(j.managed_runs().unwrap().is_empty());
    }
    #[test]
    fn queue_capacity_and_invalidated_waiters() {
        let (_dir, j) = open_temp();
        let max_jobs = OWNER_BUDGET / TARGET_WORKERS;
        for n in 0..=max_jobs {
            let id = format!("job{n}");
            j.enqueue(
                &id,
                &request(
                    "readiness",
                    json!({(format!("a{n}")):"1",(format!("b{n}")):"2",(format!("c{n}")):"3"}),
                ),
            )
            .unwrap();
            assert_eq!(j.admit(&id).unwrap(), n < max_jobs);
        }
        j.finish("job0").unwrap();
        assert!(j.admit(&format!("job{max_jobs}")).unwrap());
        j.enqueue("lost", &request("readiness", json!({"A":"1"})))
            .unwrap();
        j.invalidate_waiter("lost").unwrap();
        assert_eq!(j.status("lost").unwrap(), "failed");
        assert!(retry_request(&j.conn, "lost", "A").is_err());
        assert!(!j.admit("lost").unwrap());
    }

    #[test]
    fn begin_record_and_finish_success() {
        let (_dir, journal) = open_temp();
        journal
            .begin("run-1", &request("readiness", json!({"SER1": "11"})))
            .unwrap();
        assert_eq!(journal.status("run-1").unwrap(), "running");

        journal
            .record("run-1", "SER1", &target_result("succeeded"))
            .unwrap();
        assert_eq!(journal.status("run-1").unwrap(), "succeeded");
        assert_eq!(journal.finish("run-1").unwrap(), "succeeded");

        // Identical replay is a no-op; conflicting result is rejected.
        journal
            .record("run-1", "SER1", &target_result("succeeded"))
            .unwrap();
        assert!(journal
            .record("run-1", "SER1", &target_result("failed"))
            .is_err());
    }

    #[test]
    fn progress_is_ordered_atomic_and_rejects_late_updates() {
        let (_dir, j) = open_temp();
        j.begin("progress", &request("settings_check", json!({"A":"7"})))
            .unwrap();
        let steps = [
            json!({"id":"settings_intent","status":"succeeded","code":"private value"}),
            json!({"id":"settings_open","status":"succeeded","code":"SETTINGS_VISIBLE"}),
        ];
        assert!(j
            .progress(
                "progress",
                "A",
                &[
                    steps[0].clone(),
                    json!({"id":"bad id","status":"succeeded"})
                ]
            )
            .is_err());
        assert!(j.progress("progress", "B", &steps).is_err());
        j.progress("progress", "A", &steps).unwrap();
        let events:String=j.conn.query_row("SELECT group_concat(step_id || '/' || coalesce(code,''),',') FROM (SELECT * FROM run_events WHERE step_id IS NOT NULL ORDER BY cursor)",[],|r|r.get(0)).unwrap();
        assert_eq!(events, "settings_intent/,settings_open/SETTINGS_VISIBLE");
        j.record(
            "progress",
            "A",
            &json!({"status":"succeeded","device_id":"A"}),
        )
        .unwrap();
        assert!(j.progress("progress", "A", &steps).is_err());
    }

    #[test]
    fn finish_marks_leftover_targets_interrupted() {
        let (_dir, journal) = open_temp();
        journal
            .begin(
                "run-2",
                &request("readiness", json!({"SER1": "11", "SER2": "12"})),
            )
            .unwrap();
        journal
            .record("run-2", "SER1", &target_result("succeeded"))
            .unwrap();
        assert_eq!(journal.status("run-2").unwrap(), "running");
        assert_eq!(journal.finish("run-2").unwrap(), "partial");

        let result: String = journal
            .conn
            .query_row(
                "SELECT result FROM run_targets WHERE run_id='run-2' AND device_id='SER2'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            result,
            r#"{"code": "RUN_INTERRUPTED", "safe_retry": true, "status": "failed"}"#
        );
    }

    #[test]
    fn cancel_and_cancelled_are_cleared_by_finish() {
        let (_dir, journal) = open_temp();
        journal
            .begin("run-3", &request("smoke", json!({"SER1": "11"})))
            .unwrap();
        assert!(!journal.cancelled("run-3").unwrap());
        assert!(journal.cancel("run-3").unwrap());
        assert!(journal.cancelled("run-3").unwrap());
        assert_eq!(journal.finish("run-3").unwrap(), "failed");
        assert!(!journal.cancelled("run-3").unwrap());
        assert!(!journal.cancel("run-3").unwrap());
        assert!(!journal.cancel("missing").unwrap());
    }

    #[test]
    fn recover_settles_abandoned_runs() {
        let (_dir, journal) = open_temp();
        journal
            .begin("run-4", &request("smoke", json!({"SER1": "11"})))
            .unwrap();
        journal.recover().unwrap();
        assert_eq!(journal.status("run-4").unwrap(), "failed");
        assert_eq!(journal.finish("run-4").unwrap(), "failed");
        journal.recover().unwrap();
        assert_eq!(journal.status("run-4").unwrap(), "failed");
    }

    #[test]
    fn rejects_invalid_input_and_unknown_targets() {
        let (_dir, journal) = open_temp();
        assert!(journal
            .begin("run-5", &request("smoke", json!({"SER1": "0"})))
            .is_err());
        assert!(journal
            .begin(
                "run-5",
                &request("smoke", json!({"SER1": "11", "SER2": "11"}))
            )
            .is_err());
        journal
            .begin("run-5", &request("smoke", json!({"SER1": "11"})))
            .unwrap();
        assert!(journal
            .record("run-5", "OTHER", &target_result("succeeded"))
            .is_err());
        assert!(journal
            .record("run-5", "SER1", &json!({"status": "succeeded", "extra": 1}))
            .is_err());
        assert!(journal.status("missing").is_err());
    }

    #[test]
    fn matches_python_json_and_expected_schema_rows() {
        let (_dir, journal) = open_temp();
        journal
            .begin(
                "run-6",
                &json!({
                    "scenario": "readiness",
                    "version": "2.1.0",
                    "params": {"b": 1, "a": "тест"},
                    "bindings": {"SER1": "11"},
                }),
            )
            .unwrap();
        let (params, request_id): (String, String) = journal
            .conn
            .query_row(
                "SELECT params, request_id FROM runs WHERE run_id='run-6'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(params, r#"{"a": "\u0442\u0435\u0441\u0442", "b": 1}"#);
        assert_eq!(request_id, "run-6");
        let version: String = journal
            .conn
            .query_row(
                "SELECT version FROM run_scenario_versions WHERE run_id='run-6'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(version, "2.1.0");
    }

    #[test]
    fn corrupt_sqlite_file_fails_closed_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corrupt.sqlite3");
        let garbage = b"not a valid sqlite database header!!";
        std::fs::write(&path, garbage).unwrap();
        assert!(Journal::open(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), garbage);
    }
}
