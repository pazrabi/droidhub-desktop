//! Compare two closed journals, exposing only counters and fixed reason codes.
use rusqlite::{types::Value as Sql, Connection, OpenFlags};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};
type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "SCHEMA_INVALID_DATA";
const CORRUPT: &str = "DB_CORRUPT";
const COLUMN: &str = "SCHEMA_MISSING_COLUMN";
const TABLE: &str = "SCHEMA_MISSING_TABLE";
struct Run {
    metadata: [Sql; 4],
    params: Value,
    status: String,
    targets: BTreeMap<String, (String, Value)>,
}
type Runs = BTreeMap<String, Run>;
fn data(raw: Option<String>, nullable: bool) -> Result<Value> {
    let s = raw.as_deref().unwrap_or("").trim();
    if nullable && matches!(s, "" | "null") {
        return Ok(Value::Null);
    }
    let v: Value = serde_json::from_str(s).map_err(|_| INVALID)?;
    if v.is_object() {
        Ok(v)
    } else {
        Err(INVALID)
    }
}
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Number(a), Value::Number(b)) if a.is_f64() != b.is_f64() => {
            let (i, f) = if a.is_f64() { (b, a) } else { (a, b) };
            let f = f.as_f64().unwrap();
            let i = i
                .as_i64()
                .map(i128::from)
                .or_else(|| i.as_u64().map(i128::from));
            f.fract() == 0. && Some(f as i128) == i
        }
        _ => a == b,
    }
}
fn active(s: &str) -> bool {
    matches!(s, "queued" | "running")
}
fn valid(s: &str) -> bool {
    active(s) || matches!(s, "succeeded" | "failed" | "cancelled")
}
pub(crate) fn closed_db(path: &Path) -> Result<Connection> {
    let path = path.canonicalize().map_err(|_| "MISSING_PATH")?;
    if !path.is_file() {
        return Err("MISSING_PATH");
    }
    for suffix in ["-wal", "-journal"] {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        match std::fs::metadata(p) {
            Ok(m) if m.len() > 0 => return Err("DB_HAS_UNMERGED_CHANGES"),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(CORRUPT),
            _ => (),
        }
    }
    let mut uri = url::Url::from_file_path(path).map_err(|_| CORRUPT)?;
    uri.set_query(Some("mode=ro&immutable=1"));
    let db = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|_| CORRUPT)?;
    if db
        .query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
        .map_err(|_| CORRUPT)?
        != "ok"
    {
        return Err(CORRUPT);
    }
    if !db.table_exists(None, "runs").map_err(|_| CORRUPT)? {
        return Err(TABLE);
    }
    Ok(db)
}
fn load(path: &Path) -> Result<Runs> {
    let db = closed_db(path)?;
    let table = ["run_targets", "targets"]
        .into_iter()
        .find(|t| db.table_exists(None, *t).unwrap_or(false))
        .ok_or(TABLE)?;
    let mut runs = Runs::new();
    let mut stmt = db
        .prepare(
            "SELECT run_id,scenario,request_id,parent_run_id,created_at,status,params FROM runs",
        )
        .map_err(|_| COLUMN)?;
    let mut rows = stmt.query([]).map_err(|_| CORRUPT)?;
    while let Some(r) = rows.next().map_err(|_| CORRUPT)? {
        let id: String = r.get(0).map_err(|_| INVALID)?;
        let meta = |i: usize| r.get::<_, Sql>(i).map_err(|_| INVALID);
        let status: String = r.get(5).map_err(|_| INVALID)?;
        if (!valid(&status) && status != "partial") || runs.contains_key(&id) {
            return Err(INVALID);
        }
        runs.insert(
            id,
            Run {
                metadata: [meta(1)?, meta(2)?, meta(3)?, meta(4)?],
                params: data(r.get(6).map_err(|_| INVALID)?, false)?,
                status,
                targets: BTreeMap::new(),
            },
        );
    }
    let mut stmt = ["result", "result_json"]
        .into_iter()
        .find_map(|col| {
            db.prepare(&format!(
                "SELECT run_id,device_id,status,{col} FROM {table}"
            ))
            .ok()
        })
        .ok_or(COLUMN)?;
    let mut rows = stmt.query([]).map_err(|_| CORRUPT)?;
    while let Some(r) = rows.next().map_err(|_| CORRUPT)? {
        let id: String = r.get(0).map_err(|_| INVALID)?;
        let device: String = r.get(1).map_err(|_| INVALID)?;
        let status: String = r.get(2).map_err(|_| INVALID)?;
        let run = runs.get_mut(&id).ok_or(INVALID)?;
        let result = data(r.get(3).map_err(|_| INVALID)?, true)?;
        if !valid(&status) || run.targets.insert(device, (status, result)).is_some() {
            return Err(INVALID);
        }
    }
    Ok(runs)
}
fn regression(a: &str, b: &str) -> bool {
    a != b && (!active(a) || a == "running" && b == "queued")
}
pub fn journals(before: &Path, after: &Path) -> Value {
    let mut counts = BTreeMap::<&'static str, usize>::new();
    let mut fail = |code| *counts.entry(code).or_default() += 1;
    let mut stats = BTreeMap::<&str, usize>::new();
    for key in [
        "before_runs",
        "after_runs",
        "new_runs",
        "matching_runs",
        "runs_progressed",
        "runs_unchanged",
        "before_targets",
        "after_targets",
        "targets_terminal_preserved",
        "targets_progressed",
        "targets_active_preserved",
    ] {
        stats.insert(key, 0);
    }
    let (a, b) = (load(before), load(after));
    if let Err(e) = &a {
        fail(e)
    }
    if let Err(e) = &b {
        fail(e)
    }
    if let (Ok(a), Ok(b)) = (a, b) {
        stats.insert("before_runs", a.len());
        stats.insert("after_runs", b.len());
        stats.insert(
            "new_runs",
            b.keys().filter(|id| !a.contains_key(*id)).count(),
        );
        stats.insert("before_targets", a.values().map(|r| r.targets.len()).sum());
        stats.insert("after_targets", b.values().map(|r| r.targets.len()).sum());
        let mut inc = |k| *stats.entry(k).or_default() += 1;
        for (id, x) in a {
            let Some(y) = b.get(&id) else {
                fail("RUN_LOST");
                continue;
            };
            inc("matching_runs");
            if x.metadata != y.metadata || !same(&x.params, &y.params) {
                fail("RUN_METADATA_CHANGED")
            }
            if regression(&x.status, &y.status) {
                fail("RUN_INVALID_STATUS_TRANSITION")
            } else if x.status == y.status {
                inc("runs_unchanged")
            } else {
                inc("runs_progressed")
            }
            for key in y.targets.keys() {
                if !x.targets.contains_key(key) {
                    fail("TARGET_SET_CHANGED")
                }
            }
            for (device, (s, v)) in x.targets {
                let Some((t, w)) = y.targets.get(&device) else {
                    fail("TARGET_LOST");
                    continue;
                };
                if regression(&s, t) {
                    fail("TARGET_INVALID_STATUS_TRANSITION")
                }
                let equal = same(&v, w);
                if !equal && (!active(&s) || !v.is_null()) {
                    fail(if w.is_null() {
                        "RESULT_LOST"
                    } else {
                        "RESULT_CHANGED"
                    })
                }
                if active(&s) {
                    if s != *t || v.is_null() && !w.is_null() {
                        inc("targets_progressed")
                    } else {
                        inc("targets_active_preserved")
                    }
                } else if s == *t && equal {
                    inc("targets_terminal_preserved")
                }
            }
        }
    }
    stats.insert("violations_count", counts.values().sum());
    let reasons: Vec<_> = counts
        .iter()
        .map(|(code, count)| json!({"code":code,"count":count,"message":description(code)}))
        .collect();
    json!({"ok":counts.is_empty(),"reason_codes":counts.keys().collect::<Vec<_>>(),"reasons":reasons,"aggregates":stats})
}
fn description(code: &str) -> &'static str {
    match code {
        "MISSING_PATH" => "Database path does not exist or is not a file",
        "DB_CORRUPT" => "Database integrity check failed or database is corrupt",
        "DB_HAS_UNMERGED_CHANGES" => {
            "Use a closed snapshot without a nonempty WAL or rollback journal"
        }
        "SCHEMA_MISSING_TABLE" => "Required table is missing from database schema",
        "SCHEMA_MISSING_COLUMN" => "Required column is missing from database schema",
        "SCHEMA_INVALID_DATA" => "Journal contains invalid status or JSON data",
        "RUN_LOST" => "Existing run was removed or lost in after database",
        "RUN_METADATA_CHANGED" => "Existing run metadata was altered",
        "RUN_INVALID_STATUS_TRANSITION" => "Illegal run status transition",
        "TARGET_LOST" => "Existing target was removed or lost in after database",
        "TARGET_SET_CHANGED" => "Target set altered for existing run",
        "TARGET_INVALID_STATUS_TRANSITION" => "Illegal target status transition",
        "RESULT_LOST" => "Previously recorded terminal result was lost or cleared",
        "RESULT_CHANGED" => "Previously recorded terminal result was altered",
        _ => "Unknown error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(p: &Path, change: &str) {
        let db = Connection::open(p).unwrap();
        db.execute_batch(
            r#"CREATE TABLE runs(run_id,scenario,request_id,parent_run_id,created_at,status,params);
 CREATE TABLE run_targets(run_id,device_id,status,result);
 INSERT INTO runs VALUES('r','test','private',NULL,100,'running','{"v":[1,true]}');
 INSERT INTO run_targets VALUES('r','private','succeeded','{"x":1}');
 INSERT INTO run_targets VALUES('r','b','queued',NULL);"#,
        )
        .unwrap();
        db.execute_batch(change).unwrap();
    }
    #[test]
    fn legacy_names_and_active_progress() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("журнал #1.sqlite3");
        let b = d.path().join("b");
        fixture(&a, "");
        fixture(
            &b,
            r#"UPDATE runs SET status='succeeded',params='{"v":[1.0,true]}';
 UPDATE run_targets SET status='succeeded',result='{"x":1.0}';
 ALTER TABLE run_targets RENAME COLUMN result TO result_json;
 ALTER TABLE run_targets RENAME TO targets;"#,
        );
        let report = journals(&a, &b);
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["aggregates"]["targets_progressed"], 1);
        assert_eq!(report["aggregates"]["targets_terminal_preserved"], 1);
        assert_eq!(d.path().read_dir().unwrap().count(), 2);
    }
    #[test]
    fn corruption_regression_and_redaction() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a");
        let b = d.path().join("b");
        fixture(&a, "");
        fixture(
            &b,
            r#"UPDATE runs SET status='queued',params='{"v":[1,1]}';
 UPDATE run_targets SET result=NULL;
 DELETE FROM run_targets WHERE device_id='b';"#,
        );
        let report = journals(&a, &b);
        assert_eq!(
            report["reason_codes"],
            json!([
                "RESULT_LOST",
                "RUN_INVALID_STATUS_TRANSITION",
                "RUN_METADATA_CHANGED",
                "TARGET_LOST"
            ])
        );
        assert!(!report.to_string().contains("private"));
        std::fs::write(d.path().join("a-wal"), "pending").unwrap();
        std::fs::write(&b, "broken").unwrap();
        assert_eq!(
            journals(&a, &b)["reason_codes"],
            json!(["DB_CORRUPT", "DB_HAS_UNMERGED_CHANGES"])
        );
    }
    #[test]
    fn missing_files_are_not_created() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("missing");
        assert_eq!(journals(&p, &p)["aggregates"]["violations_count"], 2);
        assert!(!p.exists());
    }
}
