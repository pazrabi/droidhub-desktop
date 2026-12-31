//! Local read-only CLI reports. Keep a single SQLite snapshot per invocation.
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Params};
use serde_json::{json, Value};
use std::{ffi::OsString, path::Path, time::Duration};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Arguments,
    Missing,
    Journal,
}
impl Error {
    pub fn exit(&self) -> (i32, &'static str) {
        match self {
            Self::Arguments => (1, "Проверьте параметры команды"),
            Self::Missing => (2, "Запуск не найден"),
            Self::Journal => (3, "Журнал недоступен или несовместим"),
        }
    }
}
impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Journal
    }
}
type Result<T> = std::result::Result<T, Error>;
enum Query<'a> {
    History {
        limit: i64,
        before: Option<(i64, &'a str)>,
    },
    Status(&'a str),
    Report(&'a str),
    Events {
        run: &'a str,
        after: i64,
        limit: i64,
    },
}
fn id(s: &OsString) -> Result<&str> {
    s.to_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
        .ok_or(Error::Arguments)
}
fn number(s: &OsString) -> Result<i64> {
    id(s)?
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 0)
        .ok_or(Error::Arguments)
}
fn parse(args: &[OsString]) -> Result<(&Path, Query<'_>)> {
    let [op, path, tail @ ..] = args else {
        return Err(Error::Arguments);
    };
    let mut rest = tail;
    let history = op == "--history";
    let run = if history {
        None
    } else {
        let Some((run, tail)) = rest.split_first() else {
            return Err(Error::Arguments);
        };
        rest = tail;
        Some(id(run)?)
    };
    let mut limit = None;
    let mut after = None;
    let mut before = None;
    while !rest.is_empty() {
        match rest {
            [key, value, tail @ ..] if key == "--limit" && limit.is_none() && op != "--status" => {
                let n = number(value)?;
                if !(1..=100).contains(&n) {
                    return Err(Error::Arguments);
                }
                limit = Some(n);
                rest = tail;
            }
            [key, value, tail @ ..] if key == "--after" && after.is_none() && op == "--events" => {
                after = Some(number(value)?);
                rest = tail;
            }
            [key, time, key_id, tail @ ..] if key == "--before" && before.is_none() && history => {
                before = Some((number(time)?, id(key_id)?));
                rest = tail;
            }
            _ => return Err(Error::Arguments),
        }
    }
    let query = match (op.to_str(), run) {
        (Some("--history"), None) => Query::History {
            limit: limit.unwrap_or(50),
            before,
        },
        (Some("--report"), Some(run)) if limit.is_none() => Query::Report(run),
        (Some("--status"), Some(run)) => Query::Status(run),
        (Some("--events"), Some(run)) => Query::Events {
            run,
            after: after.unwrap_or(0),
            limit: limit.unwrap_or(100),
        },
        _ => return Err(Error::Arguments),
    };
    Ok((Path::new(path), query))
}
fn rows(db: &Connection, sql: &str, params: impl Params) -> Result<Vec<Value>> {
    let mut statement = db.prepare(sql)?;
    let mut result = Vec::new();
    let mut cursor = statement.query(params)?;
    while let Some(row) = cursor.next()? {
        let raw: String = row.get(0)?;
        if raw.len() > 65536 {
            return Err(Error::Journal);
        }
        result.push(serde_json::from_str(&raw).map_err(|_| Error::Journal)?);
    }
    Ok(result)
}
pub fn read(args: &[OsString]) -> Result<Value> {
    let (path, query) = parse(args)?;
    if !path.try_exists().map_err(|_| Error::Journal)? {
        return match query {
            Query::History { .. } => Ok(json!({"runs":[],"next_before":null})),
            _ => Err(Error::Missing),
        };
    }
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_millis(200))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON")?;
    let tx = db.transaction()?;
    let version: String = tx.query_row(
        "SELECT value FROM schema_meta WHERE key='schema_version'",
        [],
        |r| r.get(0),
    )?;
    if version != "1" {
        return Err(Error::Journal);
    }
    let run = match query {
        Query::History { limit, before } => {
            let mut list=rows(&tx,"SELECT json_object('run_id',run_id,'scenario',scenario,'created_at',created_at,'status',status,
                'parent_run_id',parent_run_id,'target_count',(SELECT count(*) FROM run_targets t WHERE t.run_id=r.run_id))
                FROM runs r WHERE ?1 IS NULL OR (created_at,run_id)<(?1,?2)
                ORDER BY created_at DESC,run_id DESC LIMIT ?3",params![before.map(|b|b.0),before.map(|b|b.1),limit+1])?;
            let next = if list.len() > limit as usize {
                list.pop();
                let last = list.last().ok_or(Error::Journal)?;
                json!([last["created_at"], last["run_id"]])
            } else {
                Value::Null
            };
            return Ok(json!({"runs":list,"next_before":next}));
        }
        Query::Events { run, .. } | Query::Status(run) | Query::Report(run) => run,
    };
    if let Query::Report(run) = query {
        return report(&tx, run);
    }
    let (scenario, status, created, parent): (String, String, i64, Option<String>) = tx
        .query_row(
            "SELECT scenario,status,created_at,parent_run_id FROM runs WHERE run_id=?1",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .ok_or(Error::Missing)?;
    if let Query::Events { after, limit, .. } = query {
        let table: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='run_events')",
            [],
            |row| row.get(0),
        )?;
        let events = if table {
            rows(&tx,"SELECT json_object('cursor',cursor,'device_id',device_id,'step_id',step_id,'status',status,
            'code',code,'created_at',created_at) FROM run_events WHERE run_id=?1 AND cursor>?2 ORDER BY cursor LIMIT ?3",
            params![run,after,limit])?
        } else {
            vec![]
        };
        let next = events
            .last()
            .and_then(|v| v["cursor"].as_i64())
            .unwrap_or(after);
        return Ok(json!({"run_id":run,"status":status,"events":events,"next_cursor":next}));
    }
    // Never return the raw params, plan, request, or nested result sections.
    let targets=rows(&tx,"SELECT json_object('device_id',device_id,'status',status,
         'code',CASE WHEN json_valid(result) THEN CASE WHEN json_type(result,'$.code')='text' THEN json_extract(result,'$.code') END END,
         'step',CASE WHEN json_valid(result) THEN CASE WHEN json_type(result,'$.step')='text' THEN json_extract(result,'$.step') END END,
         'battery',CASE WHEN json_valid(result) THEN CASE WHEN json_type(result,'$.battery')='integer' AND json_extract(result,'$.battery') BETWEEN 0 AND 100 THEN json_extract(result,'$.battery') END END)
         FROM run_targets WHERE run_id=?1 ORDER BY ord LIMIT 1001",[run])?;
    if targets.len() > 1000 {
        return Err(Error::Journal);
    }
    Ok(
        json!({"run_id":run,"status":status,"scenario":scenario,"parent_run_id":parent,"created_at":created,"targets":targets}),
    )
}

pub const STEPS: &[&str] = &[
    "transport",
    "android_version",
    "battery",
    "check_threshold",
    "frame",
    "boot",
    "storage",
    "memory",
    "network",
    "hardware",
    "installed_app",
    "control",
    "settings_screen",
    "settings_intent",
    "settings_open",
    "settings_reconciled",
    "env_setup",
    "network_preflight",
    "account_lookup",
    "plan_check",
    "env_check",
    "app_launch",
    "auth",
    "warmup",
];
pub const CODES: &[&str] = &[
    "USB_DISCONNECTED",
    "USB_SESSION_CHANGED",
    "ADB_UNAUTHORIZED",
    "TIMEOUT",
    "PROBE_FAILED",
    "BATTERY_LOW",
    "INVALID_FRAME",
    "RUN_INTERRUPTED",
    "BOOT_INCOMPLETE",
    "BATTERY_UNHEALTHY",
    "NO_DEFAULT_NETWORK",
    "APP_NOT_INSTALLED",
    "INPUT_NOT_SENT",
    "INPUT_BUSY_OR_PENDING",
    "INPUT_JOURNAL_FAILED",
    "INPUT_OUTCOME_UNKNOWN",
    "SCREEN_ASLEEP",
    "SETTINGS_VISIBLE",
    "ENV_MISMATCH",
    "NETWORK_COUNTRY_MISMATCH",
    "NETWORK_UNVERIFIED",
    "VPN_OFF",
    "IP_PROBE_EMPTY",
    "INVALID_REGION",
    "CANCELLED",
    "ACCOUNT_NOT_ASSIGNED",
    "USB_INPUT_BUSY",
    "SINGLE_MODE_MULTIPLE_TARGETS",
    "AUTH_FAILED",
    "APP_NOT_FOUND",
    "POOL_FILE_NOT_FOUND",
    "POOL_EMPTY",
    "WARMUP_DAY_COOLDOWN",
    "WARMUP_REGION_LOCKED",
    "WARMUP_DEVICE_MISMATCH",
    "AUTH_NOT_CONFIRMED",
    "AUTH_2FA_REQUIRED",
    "AUTH_CHALLENGE_REQUIRED",
    "AGE_VERIFICATION_REQUIRED",
    "WARMUP_PLAN_PAUSED",
    "ACCOUNT_MISMATCH",
];

pub fn clean_steps(value: &serde_json::Value) -> Option<Vec<serde_json::Value>> {
    let list = value.as_array()?;
    if list.len() > STEPS.len() {
        return None;
    }
    let mut seen = std::collections::BTreeSet::new();
    list.iter()
        .map(|step| {
            let id = step["id"].as_str()?;
            let status = step["status"].as_str()?;
            if !STEPS.contains(&id)
                || !seen.insert(id)
                || !matches!(status, "succeeded" | "failed" | "skipped" | "cancelled")
            {
                return None;
            }
            let mut out = serde_json::json!({"id":id,"status":status});
            if !step["code"].is_null() {
                let code = step["code"].as_str()?;
                if !CODES.contains(&code) {
                    return None;
                }
                out["code"] = code.into();
            }
            if let Some(summary) = crate::phone::measurements::describe(step) {
                out["summary"] = Value::String(summary);
            }
            Some(out)
        })
        .collect()
}

fn report(db: &Connection, run: &str) -> Result<Value> {
    let (scenario, status): (String, String) = db
        .query_row(
            "SELECT scenario,status FROM runs WHERE run_id=?",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(Error::Missing)?;
    let catalog: Value =
        serde_json::from_str(include_str!("../scenarios.json")).map_err(|_| Error::Journal)?;
    let known = catalog["scenarios"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["id"] == scenario));
    let valid = |s: &str| {
        matches!(
            s,
            "queued" | "running" | "failed" | "cancelled" | "succeeded"
        )
    };
    if !known || (!valid(&status) && status != "partial") {
        return Err(Error::Journal);
    }
    let mut statement=db.prepare("SELECT status,CASE WHEN length(CAST(result AS BLOB))<=65536 THEN result END FROM run_targets WHERE run_id=? ORDER BY ord LIMIT 1001")?;
    let mut rows = statement.query([run])?;
    let mut targets = Vec::new();
    while let Some(row) = rows.next()? {
        let state: String = row.get(0)?;
        if targets.len() >= 1000 || !valid(&state) {
            return Err(Error::Journal);
        }
        let raw: Option<String> = row.get(1)?;
        let result = raw
            .as_deref()
            .and_then(|v| serde_json::from_str::<Value>(v).ok())
            .unwrap_or_default();
        let steps = clean_steps(&result["steps"]).unwrap_or_default();
        let mut target = json!({"device_label":format!("Device {}",targets.len()+1),"status":state,"steps":steps});
        if let Some(code) = result["code"].as_str().filter(|s| CODES.contains(s)) {
            target["code"] = json!(code);
        }
        targets.push(target);
    }
    Ok(json!({"scenario":scenario,"status":status,"targets":targets}))
}

pub struct Active {
    pub id: String,
    pub scenario: String,
    pub status: String,
    pub total: usize,
    pub done: usize,
    pub cancelling: bool,
}
pub fn active(db: &Connection) -> rusqlite::Result<Vec<Active>> {
    let mut statement = db.prepare(
        "SELECT r.run_id,r.scenario,r.status,COUNT(t.device_id),
         SUM(t.status IN ('failed','cancelled','succeeded')),c.run_id IS NOT NULL
         FROM runs r JOIN run_targets t USING(run_id)
         LEFT JOIN run_dispatch_queue q USING(run_id)
         LEFT JOIN run_cancel_requests c USING(run_id)
         WHERE r.status IN ('queued','running') AND r.run_id GLOB 'rust-*'
         GROUP BY r.run_id ORDER BY q.position IS NOT NULL,q.position,r.created_at,r.run_id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(Active {
            id: row.get(0)?,
            scenario: row.get(1)?,
            status: row.get(2)?,
            total: row.get(3)?,
            done: row.get(4)?,
            cancelling: row.get(5)?,
        })
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn query(path: &Path, op: &str, args: &[&str]) -> Result<Value> {
        let mut input = vec![op.into(), path.as_os_str().to_owned()];
        input.extend(args.iter().map(OsString::from));
        read(&input)
    }
    #[test]
    fn cursor_boundaries_private_fields_and_legacy_schema() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("runs.sqlite3");
        let q = |op: &str, args: &[&str]| query(&db, op, args);
        assert_eq!(q("--history", &[]).unwrap()["runs"], json!([]));
        assert_eq!(q("--status", &["A"]), Err(Error::Missing));
        assert!(!db.exists());
        let c = Connection::open(&db).unwrap();
        c.execute_batch(r#"
        CREATE TABLE schema_meta(key,value);
        INSERT INTO schema_meta VALUES('schema_version','1');
        CREATE TABLE runs(run_id,scenario,status,created_at,parent_run_id,params);
        INSERT INTO runs VALUES ('a','usb_diagnostics','failed',50,NULL,'SECRET'), ('b','usb_diagnostics','failed',50,NULL,'SECRET');
        CREATE TABLE run_targets(run_id,device_id,status,ord,result);
        INSERT INTO run_targets VALUES('b','Phone2','failed',2,'bad-json'),('b','Phone1','failed',1,'{"code":"LOW","step":"battery","battery":3,"private":"SECRET"}');
        "#).unwrap();
        let first = q("--history", &["--limit", "1"]).unwrap();
        assert_eq!(first["next_before"], json!([50, "b"]));
        assert_eq!(first["runs"][0]["target_count"], 2);
        let last = q("--history", &["--before", "50", "b"]).unwrap();
        assert_eq!(last["runs"][0]["run_id"], "a");
        assert!(last["next_before"].is_null());
        let detail = q("--status", &["b"]).unwrap();
        assert_eq!(detail["targets"][0]["battery"], 3);
        assert!(detail["targets"][1]["code"].is_null());
        assert!(!format!("{first}{last}{detail}").contains("SECRET"));
        assert_eq!(
            q("--events", &["b", "--after", "7"]).unwrap()["next_cursor"],
            7
        );
        c.execute_batch("CREATE TABLE run_events(run_id,cursor,device_id,step_id,status,code,created_at);INSERT INTO run_events VALUES('b',2,'Phone1','battery','failed','LOW',50),('a',3,'X',NULL,'failed',NULL,50),('b',5,'Phone2',NULL,'failed',NULL,50)").unwrap();
        let page = q("--events", &["b", "--limit", "1"]).unwrap();
        assert_eq!(page["next_cursor"], 2);
        let next = q("--events", &["b", "--after", "2"]).unwrap();
        assert_eq!(next["events"].as_array().unwrap().len(), 1);
        assert_eq!(next["next_cursor"], 5);
        assert_eq!(q("--events", &["b' OR 1=1"]), Err(Error::Missing));
        c.execute_batch("UPDATE schema_meta SET value='2'").unwrap();
        assert_eq!(q("--history", &[]), Err(Error::Journal));
    }
    #[test]
    fn fail_before_opening_on_invalid_arguments() {
        for args in [
            vec!["--limit", "101"],
            vec!["--limit", "0"],
            vec!["--limit", "1", "--limit", "1"],
            vec!["--before", "1"],
            vec!["--after", "1"],
        ] {
            assert_eq!(
                query(Path::new("unused"), "--history", &args),
                Err(Error::Arguments)
            );
        }
    }
}
