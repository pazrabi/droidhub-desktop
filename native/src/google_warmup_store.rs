//! Хранилище многодневных планов прогрева Google и чекпоинтов ручного подтверждения.

use chrono::{DateTime, Duration, Local, SecondsFormat, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, Instant};

const READ_ERROR: &str = "Не удалось прочитать сохранённые многодневные планы.";
const FORMAT_ERROR: &str = "Формат сохранённых многодневных планов не распознан.";
const SAVE_ERROR: &str = "Не удалось сохранить многодневный план. Повторите позже.";
const INVALID_ERROR: &str = "Сохранённый многодневный план содержит некорректные данные.";
const CHECKPOINT_WRITE_ERROR: &str = "Не удалось сохранить чекпоинт.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayWarmupRule {
    pub day: u32,
    pub phase: &'static str,
    pub search_count: u32,
    pub scroll_cycles: u32,
    pub session_minutes: u32,
    pub visit_news: bool,
    pub visit_youtube: bool,
    pub visit_maps: bool,
    pub require_login_flow: bool,
    pub visit_gmail: bool,
    pub visit_play_store: bool,
}

pub fn get_day_rule(day: u32, target_days: u32) -> DayWarmupRule {
    let clamped_day = day.clamp(1, target_days.max(1));
    if clamped_day == 1 {
        return DayWarmupRule {
            day: 1,
            phase: "day1_init",
            search_count: 2,
            scroll_cycles: 2,
            session_minutes: 4,
            visit_news: false,
            visit_youtube: false,
            visit_maps: false,
            require_login_flow: true,
            visit_gmail: false,
            visit_play_store: false,
        };
    }
    if clamped_day <= 3 {
        return DayWarmupRule {
            day: clamped_day,
            phase: "search_and_news",
            search_count: 4,
            scroll_cycles: 4,
            session_minutes: 7,
            visit_news: true,
            visit_youtube: false,
            visit_maps: false,
            require_login_flow: false,
            visit_gmail: false,
            visit_play_store: false,
        };
    }
    if clamped_day <= 5 {
        return DayWarmupRule {
            day: clamped_day,
            phase: "multi_service",
            search_count: 4,
            scroll_cycles: 5,
            session_minutes: 10,
            visit_news: true,
            visit_youtube: true,
            visit_maps: true,
            require_login_flow: false,
            visit_gmail: false,
            visit_play_store: false,
        };
    }
    if clamped_day <= 14 {
        return DayWarmupRule {
            day: clamped_day,
            phase: "trust_building",
            search_count: 6,
            scroll_cycles: 6,
            session_minutes: 12,
            visit_news: true,
            visit_youtube: true,
            visit_maps: true,
            require_login_flow: false,
            visit_gmail: true,
            visit_play_store: false,
        };
    }
    DayWarmupRule {
        day: clamped_day,
        phase: "long_term_retention",
        search_count: 6,
        scroll_cycles: 6,
        session_minutes: 14,
        visit_news: true,
        visit_youtube: true,
        visit_maps: true,
        require_login_flow: false,
        visit_gmail: true,
        visit_play_store: true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanHistoryEntry {
    pub day: u32,
    pub date: String,
    pub phase: String,
    pub at: String,
}

fn de_err<E: serde::de::Error>(message: &str) -> E {
    E::custom(message)
}

impl Serialize for PlanHistoryEntry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("PlanHistoryEntry", 4)?;
        state.serialize_field("day", &self.day)?;
        state.serialize_field("date", &self.date)?;
        state.serialize_field("phase", &self.phase)?;
        state.serialize_field("at", &self.at)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for PlanHistoryEntry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let object = value
            .as_object()
            .ok_or_else(|| de_err::<D::Error>("history entry must be an object"))?;
        let day = object
            .get("day")
            .and_then(serde_json::Value::as_u64)
            .and_then(|day| u32::try_from(day).ok())
            .ok_or_else(|| de_err::<D::Error>("history day must be an unsigned integer"))?;
        let date = required_string::<D::Error>(object, "date")?;
        let phase = optional_string::<D::Error>(object, "phase", "")?;
        let at = optional_string::<D::Error>(object, "at", "")?;
        Ok(Self {
            day,
            date,
            phase,
            at,
        })
    }
}

fn required_string<E: serde::de::Error>(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<String, E> {
    object
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| de_err(&format!("field {key} must be a string")))
}

fn optional_string<E: serde::de::Error>(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    default: &str,
) -> Result<String, E> {
    match object.get(key) {
        None | Some(serde_json::Value::Null) => Ok(default.to_owned()),
        Some(serde_json::Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(de_err(&format!("field {key} must be a string"))),
    }
}

fn optional_bool<E: serde::de::Error>(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    default: bool,
) -> Result<bool, E> {
    match object.get(key) {
        None | Some(serde_json::Value::Null) => Ok(default),
        Some(serde_json::Value::Bool(value)) => Ok(*value),
        Some(_) => Err(de_err(&format!("field {key} must be a boolean"))),
    }
}

fn optional_u32<E: serde::de::Error>(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    default: u32,
) -> Result<u32, E> {
    match object.get(key) {
        None | Some(serde_json::Value::Null) => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| de_err(&format!("field {key} must be an unsigned integer"))),
    }
}

fn required_u32<E: serde::de::Error>(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<u32, E> {
    object
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| de_err(&format!("field {key} must be an unsigned integer")))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoogleRegionStatus {
    pub detected_code: String,
    pub detected_label: String,
    pub matches_target: bool,
    pub checked_at: String,
    pub checked_date: String,
    pub state: String,
    pub appeal_submitted_at: String,
    pub appeal_note: String,
}

impl Serialize for GoogleRegionStatus {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("GoogleRegionStatus", 8)?;
        state.serialize_field("detected_code", &self.detected_code)?;
        state.serialize_field("detected_label", &self.detected_label)?;
        state.serialize_field("matches_target", &self.matches_target)?;
        state.serialize_field("checked_at", &self.checked_at)?;
        state.serialize_field("checked_date", &self.checked_date)?;
        state.serialize_field("state", &self.state)?;
        state.serialize_field("appeal_submitted_at", &self.appeal_submitted_at)?;
        state.serialize_field("appeal_note", &self.appeal_note)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for GoogleRegionStatus {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let Some(object) = value.as_object() else {
            return Ok(Self::default());
        };
        Ok(Self {
            detected_code: optional_string::<D::Error>(object, "detected_code", "")?,
            detected_label: optional_string::<D::Error>(object, "detected_label", "")?,
            matches_target: optional_bool::<D::Error>(object, "matches_target", false)?,
            checked_at: optional_string::<D::Error>(object, "checked_at", "")?,
            checked_date: optional_string::<D::Error>(object, "checked_date", "")?,
            state: optional_string::<D::Error>(object, "state", "")?,
            appeal_submitted_at: optional_string::<D::Error>(object, "appeal_submitted_at", "")?,
            appeal_note: optional_string::<D::Error>(object, "appeal_note", "")?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegionHistoryEntry {
    pub date: String,
    pub code: String,
    pub label: String,
    pub state: String,
    pub at: String,
}

impl Serialize for RegionHistoryEntry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("RegionHistoryEntry", 5)?;
        state.serialize_field("date", &self.date)?;
        state.serialize_field("code", &self.code)?;
        state.serialize_field("label", &self.label)?;
        state.serialize_field("state", &self.state)?;
        state.serialize_field("at", &self.at)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for RegionHistoryEntry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let object = value
            .as_object()
            .ok_or_else(|| de_err::<D::Error>("region history entry must be an object"))?;
        Ok(Self {
            date: optional_string::<D::Error>(object, "date", "")?,
            code: optional_string::<D::Error>(object, "code", "")?,
            label: optional_string::<D::Error>(object, "label", "")?,
            state: optional_string::<D::Error>(object, "state", "")?,
            at: optional_string::<D::Error>(object, "at", "")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanActionEntry {
    pub at: String,
    pub kind: String,
    pub text: String,
}

impl Serialize for PlanActionEntry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("PlanActionEntry", 3)?;
        state.serialize_field("at", &self.at)?;
        state.serialize_field("kind", &self.kind)?;
        state.serialize_field("text", &self.text)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for PlanActionEntry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let object = value
            .as_object()
            .ok_or_else(|| de_err::<D::Error>("action entry must be an object"))?;
        Ok(Self {
            at: optional_string::<D::Error>(object, "at", "")?,
            kind: optional_string::<D::Error>(object, "kind", "")?,
            text: optional_string::<D::Error>(object, "text", "")?,
        })
    }
}

pub fn normalize_run_mode(raw: &str) -> &'static str {
    if raw.trim().eq_ignore_ascii_case("hybrid") || raw.trim().eq_ignore_ascii_case("scheduled") {
        "hybrid"
    } else {
        "continuous"
    }
}

pub fn target_waves_for_day(day: u32, _target_days: u32) -> u32 {
    match day {
        0..=1 => 2,
        2..=3 => 3,
        _ => 4,
    }
}

/// Returns a deterministic-per-day randomized wave target for natural human pacing.
/// Stable across waves of the same day/account, varies across days and accounts.
pub fn daily_target_waves(account_entry_id: &str, date: &str, day: u32, is_instagram: bool) -> u32 {
    use sha2::{Digest, Sha256};
    let (min_w, max_w) = if is_instagram {
        match day {
            0..=2 => (2u32, 4u32),
            3..=5 => (3u32, 5u32),
            _ => (3u32, 6u32),
        }
    } else {
        match day {
            0..=1 => (2u32, 4u32),
            2..=3 => (3u32, 5u32),
            _ => (3u32, 6u32),
        }
    };
    let mut hasher = Sha256::new();
    hasher.update(account_entry_id.as_bytes());
    hasher.update(b":");
    hasher.update(date.as_bytes());
    hasher.update(if is_instagram { b":ig" } else { b":gg" });
    let digest = hasher.finalize();
    let sample = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
    min_w + (sample % (max_w - min_w + 1))
}

/// Returns today's YYYY-MM-DD date in the target region's timezone (falling back to local).
pub fn region_today_str(timezone: &str, now_utc: DateTime<Utc>) -> String {
    if let Ok(tz) = timezone.parse::<chrono_tz::Tz>() {
        return now_utc.with_timezone(&tz).format("%Y-%m-%d").to_string();
    }
    now_utc.with_timezone(&Local).format("%Y-%m-%d").to_string()
}

pub fn timestamp_rfc3339_utc(raw: &str) -> Option<DateTime<Utc>> {
    parse_rfc3339_utc(raw)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRecord {
    pub account_entry_id: String,
    pub region: String,
    pub device_id: String,
    pub target_days: u32,
    pub auth_route: String,
    pub strict_env: bool,
    pub tg_notify: bool,
    pub auto_continue: bool,
    pub paused: bool,
    pub pause_after: bool,
    pub daily_time: String,
    pub next_session_at: String,
    pub completed_days: u32,
    pub last_session_date: String,
    pub last_session_at: String,
    pub status: String,
    pub history: Vec<PlanHistoryEntry>,
    pub region_status: GoogleRegionStatus,
    pub region_history: Vec<RegionHistoryEntry>,
    pub used_topics: Vec<String>,
    pub auto_retry_count: u32,
    pub auto_retry_date: String,
    pub auto_retry_after: String,
    pub run_mode: String,
    pub current_activity: String,
    pub activity_updated_at: String,
    pub next_wave_at: String,
    pub waves_today: u32,
    pub waves_date: String,
    pub action_log: Vec<PlanActionEntry>,
}

impl Serialize for PlanRecord {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("PlanRecord", 30)?;
        state.serialize_field("account_entry_id", &self.account_entry_id)?;
        state.serialize_field("region", &self.region)?;
        state.serialize_field("device_id", &self.device_id)?;
        state.serialize_field("target_days", &self.target_days)?;
        state.serialize_field("auth_route", &self.auth_route)?;
        state.serialize_field("strict_env", &self.strict_env)?;
        state.serialize_field("tg_notify", &self.tg_notify)?;
        state.serialize_field("auto_continue", &self.auto_continue)?;
        state.serialize_field("paused", &self.paused)?;
        state.serialize_field("pause_after", &self.pause_after)?;
        state.serialize_field("daily_time", &self.daily_time)?;
        state.serialize_field("next_session_at", &self.next_session_at)?;
        state.serialize_field("completed_days", &self.completed_days)?;
        state.serialize_field("last_session_date", &self.last_session_date)?;
        state.serialize_field("last_session_at", &self.last_session_at)?;
        state.serialize_field("status", &self.status)?;
        state.serialize_field("history", &self.history)?;
        state.serialize_field("region_status", &self.region_status)?;
        state.serialize_field("region_history", &self.region_history)?;
        state.serialize_field("used_topics", &self.used_topics)?;
        state.serialize_field("auto_retry_count", &self.auto_retry_count)?;
        state.serialize_field("auto_retry_date", &self.auto_retry_date)?;
        state.serialize_field("auto_retry_after", &self.auto_retry_after)?;
        state.serialize_field("run_mode", &self.run_mode)?;
        state.serialize_field("current_activity", &self.current_activity)?;
        state.serialize_field("activity_updated_at", &self.activity_updated_at)?;
        state.serialize_field("next_wave_at", &self.next_wave_at)?;
        state.serialize_field("waves_today", &self.waves_today)?;
        state.serialize_field("waves_date", &self.waves_date)?;
        state.serialize_field("action_log", &self.action_log)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for PlanRecord {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let object = value
            .as_object()
            .ok_or_else(|| de_err::<D::Error>("plan must be an object"))?;
        let history = match object.get("history") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .map(|item| {
                    PlanHistoryEntry::deserialize(item.clone())
                        .map_err(|_| de_err::<D::Error>("invalid history entry"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(de_err::<D::Error>("history must be an array")),
        };
        let region_status = match object.get("region_status") {
            None | Some(serde_json::Value::Null) => GoogleRegionStatus::default(),
            Some(v) => GoogleRegionStatus::deserialize(v.clone()).unwrap_or_default(),
        };
        let region_history = match object.get("region_history") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .filter_map(|item| RegionHistoryEntry::deserialize(item.clone()).ok())
                .collect(),
            Some(_) => Vec::new(),
        };
        let used_topics = match object.get("used_topics") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect(),
            Some(_) => Vec::new(),
        };
        let action_log = match object.get("action_log") {
            None | Some(serde_json::Value::Null) => Vec::new(),
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .filter_map(|item| PlanActionEntry::deserialize(item.clone()).ok())
                .collect(),
            Some(_) => Vec::new(),
        };
        let auto_retry_count = object
            .get("auto_retry_count")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let waves_today = object
            .get("waves_today")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        // Legacy records without `run_mode` keep their daily hybrid cadence until switched.
        let run_mode = optional_string::<D::Error>(object, "run_mode", "hybrid")?;
        Ok(Self {
            account_entry_id: optional_string::<D::Error>(object, "account_entry_id", "")?,
            region: optional_string::<D::Error>(object, "region", "")?,
            device_id: required_string::<D::Error>(object, "device_id")?,
            target_days: required_u32::<D::Error>(object, "target_days")?,
            auth_route: optional_string::<D::Error>(object, "auth_route", "android_settings")?,
            strict_env: optional_bool::<D::Error>(object, "strict_env", true)?,
            tg_notify: optional_bool::<D::Error>(object, "tg_notify", true)?,
            auto_continue: optional_bool::<D::Error>(object, "auto_continue", true)?,
            paused: optional_bool::<D::Error>(object, "paused", false)?,
            pause_after: optional_bool::<D::Error>(object, "pause_after", false)?,
            daily_time: optional_string::<D::Error>(object, "daily_time", "")?,
            next_session_at: optional_string::<D::Error>(object, "next_session_at", "")?,
            completed_days: optional_u32::<D::Error>(object, "completed_days", 0)?,
            last_session_date: optional_string::<D::Error>(object, "last_session_date", "")?,
            last_session_at: optional_string::<D::Error>(object, "last_session_at", "")?,
            status: optional_string::<D::Error>(object, "status", "active")?,
            history,
            region_status,
            region_history,
            used_topics,
            auto_retry_count,
            auto_retry_date: optional_string::<D::Error>(object, "auto_retry_date", "")?,
            auto_retry_after: optional_string::<D::Error>(object, "auto_retry_after", "")?,
            run_mode: normalize_run_mode(&run_mode).to_owned(),
            current_activity: optional_string::<D::Error>(object, "current_activity", "")?,
            activity_updated_at: optional_string::<D::Error>(object, "activity_updated_at", "")?,
            next_wave_at: optional_string::<D::Error>(object, "next_wave_at", "")?,
            waves_today,
            waves_date: optional_string::<D::Error>(object, "waves_date", "")?,
            action_log,
        })
    }
}

fn default_auth_route() -> String {
    "android_settings".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    Store(String),
    Probe(&'static str),
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanError::Store(message) => f.write_str(message),
            PlanError::Probe(code) => f.write_str(code),
        }
    }
}

impl std::error::Error for PlanError {}

pub enum PlanChange {
    Pause { paused: bool, after_session: bool },
    End,
    DailyTime(chrono::NaiveTime),
    RunMode(String),
}

pub struct PlanStore {
    path: PathBuf,
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    if dir.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)?;
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = parent_dir(path);
    ensure_private_dir(dir).map_err(|e| e.to_string())?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    temp.write_all(bytes).map_err(|e| e.to_string())?;
    temp.as_file().sync_all().map_err(|e| e.to_string())?;
    temp.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

fn today_string() -> String {
    Local::now().date_naive().format("%Y-%m-%d").to_string()
}

fn now_rfc3339(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn random_below(bound: u32) -> u32 {
    let mut bytes = [0u8; 4];
    let _ = getrandom::fill(&mut bytes);
    u32::from_le_bytes(bytes) % bound
}

fn next_fixed_time(time: chrono::NaiveTime, earliest: DateTime<Local>) -> Option<String> {
    let mut date = earliest.date_naive();
    // A clock change can skip the requested local time entirely.
    for _ in 0..3 {
        if let Some(at) = Local.from_local_datetime(&date.and_time(time)).earliest() {
            if at >= earliest {
                return Some(now_rfc3339(at.with_timezone(&Utc)));
            }
        }
        date = date.succ_opt()?;
    }
    None
}

fn compute_next_session_at(now_utc: DateTime<Utc>, daily_time: &str) -> String {
    let local_now = now_utc.with_timezone(&Local);
    let tomorrow = local_now
        .date_naive()
        .succ_opt()
        .unwrap_or_else(|| local_now.date_naive());
    if let Ok(time) = chrono::NaiveTime::parse_from_str(daily_time, "%H:%M") {
        let minimum = local_now + Duration::hours(18);
        let start = tomorrow
            .and_hms_opt(0, 0, 0)
            .and_then(|t| Local.from_local_datetime(&t).earliest())
            .unwrap_or(minimum);
        if let Some(at) = next_fixed_time(time, minimum.max(start)) {
            return at;
        }
    }
    let hour = 10 + random_below(7);
    let minute = random_below(60);
    let target_local = tomorrow
        .and_hms_opt(hour, minute, 0)
        .and_then(|naive| Local.from_local_datetime(&naive).earliest())
        .unwrap_or_else(|| local_now + Duration::hours(20));
    let min_next = local_now + Duration::hours(18);
    let chosen = if target_local >= min_next {
        target_local
    } else {
        min_next
    };
    chosen
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parse_rfc3339_utc(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.trim())
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

impl PlanStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn default_path() -> PathBuf {
        crate::paths::storage_dir().join("google_warmup_plans.json")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the earliest UTC time when `device_id` may start a warmup wave
    /// after any active plan in a peer store finished within `cooldown_secs`.
    pub fn peer_cooldown_until(
        &self,
        device_id: &str,
        now_utc: DateTime<Utc>,
        cooldown_secs: i64,
    ) -> Option<DateTime<Utc>> {
        let plans = self.unfinished().ok()?;
        plans
            .into_iter()
            .filter(|p| p.device_id == device_id)
            .filter_map(|p| parse_rfc3339_utc(&p.last_session_at))
            .map(|last| last + Duration::seconds(cooldown_secs))
            .filter(|until| *until > now_utc)
            .max()
    }

    fn read_all(&self) -> Result<BTreeMap<String, PlanRecord>, PlanError> {
        let raw = match std::fs::read_to_string(&self.path) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new())
            }
            Err(_) => return Err(PlanError::Store(READ_ERROR.to_owned())),
        };
        let value: serde_json::Value =
            serde_json::from_str(&raw).map_err(|_| PlanError::Store(READ_ERROR.to_owned()))?;
        let object = value
            .as_object()
            .ok_or_else(|| PlanError::Store(FORMAT_ERROR.to_owned()))?;
        if object.values().any(|plan| !plan.is_object()) {
            return Err(PlanError::Store(FORMAT_ERROR.to_owned()));
        }
        let mut plans = BTreeMap::new();
        for (key, value) in object {
            let mut plan: PlanRecord = serde_json::from_value(value.clone())
                .map_err(|_| PlanError::Store(FORMAT_ERROR.to_owned()))?;
            if plan.account_entry_id.is_empty() {
                plan.account_entry_id = key.clone();
            }
            plans.insert(key.clone(), plan);
        }
        Ok(plans)
    }

    fn write_all(&self, plans: &BTreeMap<String, PlanRecord>) -> Result<(), PlanError> {
        let bytes = serde_json::to_vec_pretty(plans)
            .map_err(|_| PlanError::Store(SAVE_ERROR.to_owned()))?;
        write_atomic(&self.path, &bytes).map_err(|_| PlanError::Store(SAVE_ERROR.to_owned()))
    }

    fn lock(&self) -> Result<File, PlanError> {
        let lock_path = self.path.with_extension("lock");
        let dir = parent_dir(&lock_path);
        ensure_private_dir(dir).map_err(|_| PlanError::Store(SAVE_ERROR.to_owned()))?;
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|_| PlanError::Store(SAVE_ERROR.to_owned()))?;
        let deadline = Instant::now() + StdDuration::from_secs(2);
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(StdDuration::from_millis(25));
                }
                Err(_) => return Err(PlanError::Store(SAVE_ERROR.to_owned())),
            }
        }
    }

    fn with_edit<T>(
        &self,
        edit: impl FnOnce(&mut BTreeMap<String, PlanRecord>) -> Result<(T, bool), PlanError>,
    ) -> Result<T, PlanError> {
        ensure_private_dir(parent_dir(&self.path))
            .map_err(|_| PlanError::Store(SAVE_ERROR.to_owned()))?;
        let _guard = self.lock()?;
        let mut plans = self.read_all()?;
        let (result, changed) = edit(&mut plans)?;
        if changed {
            self.write_all(&plans)?;
        }
        Ok(result)
    }

    pub fn get(&self, account_entry_id: &str) -> Result<Option<PlanRecord>, String> {
        let plans = self.read_all().map_err(|error| error.to_string())?;
        Ok(plans.get(account_entry_id).cloned())
    }

    pub fn unfinished(&self) -> Result<Vec<PlanRecord>, String> {
        let plans = self.read_all().map_err(|error| error.to_string())?;
        let mut rows = Vec::new();
        for (account, plan) in plans {
            if matches!(plan.status.as_str(), "completed" | "cancelled") {
                continue;
            }
            if account.is_empty() || plan.device_id.is_empty() || plan.target_days == 0 {
                return Err(INVALID_ERROR.to_owned());
            }
            if plan.completed_days < plan.target_days {
                let mut row = plan;
                row.account_entry_id = account;
                rows.push(row);
            }
        }
        Ok(rows)
    }

    pub fn completed(&self) -> Result<Vec<PlanRecord>, String> {
        let plans = self.read_all().map_err(|error| error.to_string())?;
        let mut rows = Vec::new();
        for (account, plan) in plans {
            if plan.status != "completed" && plan.completed_days < plan.target_days {
                continue;
            }
            if plan.status == "cancelled" {
                continue;
            }
            if account.is_empty() || plan.device_id.is_empty() || plan.target_days == 0 {
                continue;
            }
            let mut row = plan;
            row.account_entry_id = account;
            rows.push(row);
        }
        rows.sort_by(|a, b| b.last_session_at.cmp(&a.last_session_at));
        Ok(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_region_check(
        &self,
        account_entry_id: &str,
        detected_code: &str,
        detected_label: &str,
        state: &str,
        appeal_note: &str,
        mark_appeal_submitted: bool,
        today: Option<&str>,
    ) -> Result<Option<(PlanRecord, String)>, String> {
        let today_str = today.map(str::to_owned).unwrap_or_else(today_string);
        let now_iso = now_rfc3339(Utc::now());
        self.with_edit(|plans| {
            let Some(plan) = plans.get_mut(account_entry_id) else {
                return Ok((None, false));
            };
            let prev_code = plan.region_status.detected_code.clone();
            let clean_code = detected_code.trim().to_uppercase();
            let matches_target = !clean_code.is_empty()
                && !plan.region.trim().is_empty()
                && clean_code.eq_ignore_ascii_case(plan.region.trim());
            plan.region_status.detected_code = clean_code.clone();
            plan.region_status.detected_label = detected_label.trim().to_owned();
            plan.region_status.matches_target = matches_target;
            plan.region_status.checked_at = now_iso.clone();
            // Only lock out further checks for the day once a real country code is read.
            if !clean_code.is_empty() {
                plan.region_status.checked_date = today_str.clone();
            }
            plan.region_status.state = state.to_owned();
            if !appeal_note.is_empty() {
                plan.region_status.appeal_note = appeal_note.to_owned();
            }
            if mark_appeal_submitted {
                plan.region_status.appeal_submitted_at = now_iso.clone();
            }
            plan.region_history.push(RegionHistoryEntry {
                date: today_str,
                code: clean_code,
                label: detected_label.trim().to_owned(),
                state: state.to_owned(),
                at: now_iso,
            });
            let len = plan.region_history.len();
            if len > 30 {
                plan.region_history.drain(0..len - 30);
            }
            let mut copy = plan.clone();
            copy.account_entry_id = account_entry_id.to_owned();
            Ok((Some((copy, prev_code)), true))
        })
        .map_err(|error| error.to_string())
    }

    pub fn record_used_topics(
        &self,
        account_entry_id: &str,
        topics: &[String],
    ) -> Result<(), String> {
        if topics.is_empty() {
            return Ok(());
        }
        self.with_edit(|plans| {
            let Some(plan) = plans.get_mut(account_entry_id) else {
                return Ok(((), false));
            };
            for topic in topics {
                if !plan.used_topics.iter().any(|existing| existing == topic) {
                    plan.used_topics.push(topic.clone());
                }
            }
            let len = plan.used_topics.len();
            if len > 40 {
                plan.used_topics.drain(0..len - 40);
            }
            Ok(((), true))
        })
        .map_err(|error| error.to_string())
    }

    pub fn record_auto_retry(
        &self,
        account_entry_id: &str,
        now_utc: Option<DateTime<Utc>>,
    ) -> Result<Option<PlanRecord>, String> {
        let current = now_utc.unwrap_or_else(Utc::now);
        let today_str = current
            .with_timezone(&Local)
            .date_naive()
            .format("%Y-%m-%d")
            .to_string();
        self.with_edit(|plans| {
            let Some(plan) = plans.get_mut(account_entry_id) else {
                return Ok((None, false));
            };
            if plan.auto_retry_date != today_str {
                plan.auto_retry_date = today_str;
                plan.auto_retry_count = 0;
            }
            if plan.auto_retry_count >= 3 {
                return Ok((None, false));
            }
            let delay_mins = match plan.auto_retry_count {
                0 => 30,
                1 => 60,
                _ => 120,
            };
            plan.auto_retry_count += 1;
            plan.auto_retry_after = now_rfc3339(current + Duration::minutes(delay_mins));
            let mut copy = plan.clone();
            copy.account_entry_id = account_entry_id.to_owned();
            Ok((Some(copy), true))
        })
        .map_err(|error| error.to_string())
    }

    pub fn clear_auto_retry(&self, account_entry_id: &str) -> Result<(), String> {
        self.with_edit(|plans| {
            let Some(plan) = plans.get_mut(account_entry_id) else {
                return Ok(((), false));
            };
            if plan.auto_retry_count == 0
                && plan.auto_retry_date.is_empty()
                && plan.auto_retry_after.is_empty()
            {
                return Ok(((), false));
            }
            plan.auto_retry_count = 0;
            plan.auto_retry_date.clear();
            plan.auto_retry_after.clear();
            Ok(((), true))
        })
        .map_err(|error| error.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_session(
        &self,
        account_entry_id: &str,
        device_id: &str,
        region: &str,
        target_days: u32,
        auth_route: &str,
        strict_env: bool,
        tg_notify: bool,
        auto_continue: bool,
        force_session: bool,
        today: Option<&str>,
    ) -> Result<(u32, DayWarmupRule, bool), PlanError> {
        self.prepare_session_with_mode(
            account_entry_id,
            device_id,
            region,
            target_days,
            auth_route,
            strict_env,
            tg_notify,
            auto_continue,
            force_session,
            "hybrid",
            today,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_session_with_mode(
        &self,
        account_entry_id: &str,
        device_id: &str,
        region: &str,
        target_days: u32,
        auth_route: &str,
        strict_env: bool,
        tg_notify: bool,
        auto_continue: bool,
        force_session: bool,
        run_mode: &str,
        today: Option<&str>,
    ) -> Result<(u32, DayWarmupRule, bool), PlanError> {
        let today_str = today.map(str::to_owned).unwrap_or_else(today_string);
        let norm_mode = normalize_run_mode(run_mode);
        let continuous = norm_mode == "continuous";
        self.with_edit(|plans| {
            let needs_new = match plans.get(account_entry_id) {
                None => true,
                Some(plan) => plan.status == "cancelled",
            };
            if needs_new {
                plans.insert(
                    account_entry_id.to_owned(),
                    PlanRecord {
                        account_entry_id: account_entry_id.to_owned(),
                        region: region.to_owned(),
                        device_id: device_id.to_owned(),
                        target_days,
                        auth_route: auth_route.to_owned(),
                        strict_env,
                        tg_notify,
                        auto_continue,
                        paused: false,
                        pause_after: false,
                        daily_time: String::new(),
                        next_session_at: String::new(),
                        completed_days: 0,
                        last_session_date: String::new(),
                        last_session_at: String::new(),
                        status: "active".to_owned(),
                        history: Vec::new(),
                        region_status: GoogleRegionStatus::default(),
                        region_history: Vec::new(),
                        used_topics: Vec::new(),
                        auto_retry_count: 0,
                        auto_retry_date: String::new(),
                        auto_retry_after: String::new(),
                        run_mode: norm_mode.to_owned(),
                        current_activity: String::new(),
                        activity_updated_at: String::new(),
                        next_wave_at: String::new(),
                        waves_today: 0,
                        waves_date: String::new(),
                        action_log: Vec::new(),
                    },
                );
                return Ok(((1, get_day_rule(1, target_days), false), true));
            }
            let plan = plans.get(account_entry_id).expect("plan exists");
            let completed = plan.completed_days;
            if completed > 0 {
                if !plan.region.is_empty() && plan.region != region {
                    return Err(PlanError::Probe("WARMUP_REGION_LOCKED"));
                }
                if !plan.device_id.is_empty() && plan.device_id != device_id {
                    return Err(PlanError::Probe("WARMUP_DEVICE_MISMATCH"));
                }
            }
            if completed >= target_days {
                return Ok((
                    (target_days, get_day_rule(target_days, target_days), true),
                    false,
                ));
            }
            if !force_session && (plan.paused || plan.status == "paused") {
                return Err(PlanError::Probe("WARMUP_PLAN_PAUSED"));
            }
            if !force_session && !continuous && plan.last_session_date == today_str {
                return Err(PlanError::Probe("WARMUP_DAY_COOLDOWN"));
            }
            let plan = plans.get_mut(account_entry_id).expect("plan exists");
            plan.auth_route = auth_route.to_owned();
            plan.strict_env = strict_env;
            plan.tg_notify = tg_notify;
            plan.run_mode = norm_mode.to_owned();
            let next_day = completed + 1;
            Ok(((next_day, get_day_rule(next_day, target_days), false), true))
        })
    }

    pub fn set_activity(
        &self,
        account_entry_id: &str,
        activity: &str,
        next_wave_at: Option<&str>,
        action_kind: Option<&str>,
        action_text: Option<&str>,
    ) -> Result<(), String> {
        let now_iso = now_rfc3339(Utc::now());
        self.with_edit(|plans| {
            let Some(plan) = plans.get_mut(account_entry_id) else {
                return Ok(((), false));
            };
            plan.current_activity = activity.to_owned();
            plan.activity_updated_at = now_iso.clone();
            if let Some(next_at) = next_wave_at {
                plan.next_wave_at = next_at.to_owned();
            }
            if let Some(text) = action_text.filter(|t| !t.trim().is_empty()) {
                plan.action_log.push(PlanActionEntry {
                    at: now_iso,
                    kind: action_kind.unwrap_or("info").to_owned(),
                    text: text.to_owned(),
                });
                let len = plan.action_log.len();
                if len > 40 {
                    plan.action_log.drain(0..len - 40);
                }
            }
            Ok(((), true))
        })
        .map_err(|error| error.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_wave_progress(
        &self,
        account_entry_id: &str,
        device_id: &str,
        region: &str,
        target_days: u32,
        day: u32,
        phase: &str,
        target_waves: u32,
        next_wave_at: &str,
        activity: &str,
        action_text: &str,
        auth_route: &str,
        strict_env: bool,
        tg_notify: bool,
        today: Option<&str>,
    ) -> Result<(PlanRecord, bool), String> {
        let today_str = today.map(str::to_owned).unwrap_or_else(today_string);
        let now_iso = now_rfc3339(Utc::now());
        self.with_edit(|plans| {
            let Some(plan) = plans.get_mut(account_entry_id) else {
                return Ok((
                    (
                        PlanRecord {
                            account_entry_id: account_entry_id.to_owned(),
                            region: region.to_owned(),
                            device_id: device_id.to_owned(),
                            target_days,
                            auth_route: auth_route.to_owned(),
                            strict_env,
                            tg_notify,
                            auto_continue: true,
                            paused: false,
                            pause_after: false,
                            daily_time: String::new(),
                            next_session_at: String::new(),
                            completed_days: 0,
                            last_session_date: String::new(),
                            last_session_at: String::new(),
                            status: "cancelled".to_owned(),
                            history: Vec::new(),
                            region_status: GoogleRegionStatus::default(),
                            region_history: Vec::new(),
                            used_topics: Vec::new(),
                            auto_retry_count: 0,
                            auto_retry_date: String::new(),
                            auto_retry_after: String::new(),
                            run_mode: "continuous".to_owned(),
                            current_activity: String::new(),
                            activity_updated_at: String::new(),
                            next_wave_at: String::new(),
                            waves_today: 0,
                            waves_date: String::new(),
                            action_log: Vec::new(),
                        },
                        false,
                    ),
                    false,
                ));
            };
            if plan.status == "cancelled" {
                return Ok(((plan.clone(), false), false));
            }
            if plan.waves_date != today_str {
                plan.waves_date = today_str.clone();
                plan.waves_today = 0;
            }
            plan.waves_today += 1;
            plan.account_entry_id = account_entry_id.to_owned();
            plan.region = region.to_owned();
            plan.device_id = device_id.to_owned();
            plan.target_days = target_days;
            plan.auth_route = auth_route.to_owned();
            plan.strict_env = strict_env;
            plan.tg_notify = tg_notify;
            plan.run_mode = "continuous".to_owned();
            plan.paused |= plan.pause_after || plan.status == "paused";
            plan.pause_after = false;
            plan.last_session_at = now_iso.clone();
            plan.auto_retry_count = 0;
            plan.auto_retry_date.clear();
            plan.auto_retry_after.clear();
            plan.current_activity = activity.to_owned();
            plan.activity_updated_at = now_iso.clone();
            plan.next_wave_at = next_wave_at.to_owned();
            if !action_text.trim().is_empty() {
                plan.action_log.push(PlanActionEntry {
                    at: now_iso.clone(),
                    kind: "wave".to_owned(),
                    text: action_text.to_owned(),
                });
                let len = plan.action_log.len();
                if len > 40 {
                    plan.action_log.drain(0..len - 40);
                }
            }
            let day_completed =
                plan.waves_today >= target_waves.max(1) && plan.last_session_date != today_str;
            if day_completed {
                plan.completed_days = plan.completed_days.max(day);
                plan.last_session_date = today_str.clone();
                plan.history.push(PlanHistoryEntry {
                    day,
                    date: today_str,
                    phase: phase.to_owned(),
                    at: now_iso,
                });
                let len = plan.history.len();
                if len > 60 {
                    plan.history.drain(0..len - 60);
                }
            }
            let done = plan.completed_days >= plan.target_days;
            plan.paused &= !done;
            plan.status = if done { "completed" } else { "active" }.to_owned();
            if done {
                plan.next_wave_at.clear();
                plan.next_session_at.clear();
                plan.current_activity = "План завершён".to_owned();
            }
            Ok(((plan.clone(), day_completed), true))
        })
        .map_err(|error| error.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_session(
        &self,
        account_entry_id: &str,
        device_id: &str,
        region: &str,
        target_days: u32,
        day: u32,
        phase: &str,
        already_completed: bool,
        auth_route: &str,
        strict_env: bool,
        tg_notify: bool,
        today: Option<&str>,
    ) -> Result<PlanRecord, String> {
        let today_str = today.map(str::to_owned).unwrap_or_else(today_string);
        let now_utc = Utc::now();
        let now_iso = now_rfc3339(now_utc);
        let mut recorded = self
            .with_edit(|plans| {
                let mut plan = plans.get(account_entry_id).cloned().unwrap_or(PlanRecord {
                    account_entry_id: account_entry_id.to_owned(),
                    region: region.to_owned(),
                    device_id: device_id.to_owned(),
                    target_days,
                    auth_route: default_auth_route(),
                    strict_env: true,
                    tg_notify: true,
                    auto_continue: true,
                    paused: false,
                    pause_after: false,
                    daily_time: String::new(),
                    next_session_at: String::new(),
                    completed_days: 0,
                    last_session_date: String::new(),
                    last_session_at: String::new(),
                    status: "active".to_owned(),
                    history: Vec::new(),
                    region_status: GoogleRegionStatus::default(),
                    region_history: Vec::new(),
                    used_topics: Vec::new(),
                    auto_retry_count: 0,
                    auto_retry_date: String::new(),
                    auto_retry_after: String::new(),
                    run_mode: "hybrid".to_owned(),
                    current_activity: String::new(),
                    activity_updated_at: String::new(),
                    next_wave_at: String::new(),
                    waves_today: 0,
                    waves_date: String::new(),
                    action_log: Vec::new(),
                });
                if plan.status == "cancelled" {
                    return Ok((plan, false));
                }
                plan.account_entry_id = account_entry_id.to_owned();
                plan.region = region.to_owned();
                plan.device_id = device_id.to_owned();
                plan.target_days = target_days;
                plan.auth_route = auth_route.to_owned();
                plan.strict_env = strict_env;
                plan.tg_notify = tg_notify;
                plan.paused |= plan.pause_after || plan.status == "paused";
                plan.pause_after = false;
                if !already_completed {
                    plan.completed_days = plan.completed_days.max(day);
                }
                plan.last_session_date = today_str.clone();
                plan.last_session_at = now_iso.clone();
                plan.auto_retry_count = 0;
                plan.auto_retry_date.clear();
                plan.auto_retry_after.clear();
                let done = plan.completed_days >= plan.target_days;
                plan.paused &= !done;
                plan.status = if done { "completed" } else { "active" }.to_owned();
                plan.next_session_at = if done {
                    String::new()
                } else {
                    compute_next_session_at(now_utc, &plan.daily_time)
                };
                plan.history.push(PlanHistoryEntry {
                    day,
                    date: today_str.clone(),
                    phase: phase.to_owned(),
                    at: now_iso.clone(),
                });
                let len = plan.history.len();
                if len > 60 {
                    plan.history.drain(0..len - 60);
                }
                plans.insert(account_entry_id.to_owned(), plan.clone());
                Ok((plan, true))
            })
            .map_err(|error| error.to_string())?;
        recorded.account_entry_id = account_entry_id.to_owned();
        Ok(recorded)
    }

    pub fn set_paused(
        &self,
        account_entry_id: &str,
        paused: bool,
    ) -> Result<Option<PlanRecord>, String> {
        self.with_edit(|plans| {
            let Some(plan) = plans.get_mut(account_entry_id) else {
                return Ok((None, false));
            };
            if matches!(plan.status.as_str(), "completed" | "cancelled") {
                return Ok((None, false));
            }
            plan.pause_after = false;
            plan.paused = paused;
            if !paused && plan.status == "paused" {
                plan.status = "active".to_owned();
            }
            Ok((Some(plan.clone()), true))
        })
        .map_err(|error| error.to_string())
    }

    pub fn cancel_plan(&self, account_entry_id: &str) -> Result<Option<PlanRecord>, String> {
        self.with_edit(|plans| {
            let Some(plan) = plans.get_mut(account_entry_id) else {
                return Ok((None, false));
            };
            if matches!(plan.status.as_str(), "cancelled" | "completed") {
                return Ok((None, false));
            }
            plan.pause_after = false;
            plan.status = "cancelled".to_owned();
            plan.auto_continue = false;
            plan.paused = false;
            plan.next_session_at.clear();
            Ok((Some(plan.clone()), true))
        })
        .map_err(|error| error.to_string())
    }

    /// Recheck the plan under the same lock used to record a completed day.
    /// A confirmation opened before a session finished must never edit its successor.
    pub fn apply_change(&self, expected: &PlanRecord, change: PlanChange) -> Result<(), String> {
        self.with_edit(|plans| {
            let stale =
                || PlanError::Store("План изменился. Проверьте его и повторите действие.".into());
            let plan = plans
                .get_mut(&expected.account_entry_id)
                .ok_or_else(stale)?;
            plan.account_entry_id.clone_from(&expected.account_entry_id);
            if plan != expected || matches!(plan.status.as_str(), "completed" | "cancelled") {
                return Err(stale());
            }
            match change {
                PlanChange::Pause {
                    paused,
                    after_session,
                } => {
                    plan.pause_after = paused && after_session;
                    plan.paused = paused && !after_session;
                    if plan.status == "paused" {
                        plan.status = "active".into();
                    }
                }
                PlanChange::End => {
                    plan.status = "cancelled".into();
                    plan.auto_continue = false;
                    plan.paused = false;
                    plan.pause_after = false;
                    plan.next_session_at.clear();
                }
                PlanChange::RunMode(mode) => {
                    let norm = normalize_run_mode(&mode);
                    plan.run_mode = norm.to_owned();
                    let now_iso = now_rfc3339(Utc::now());
                    if norm == "continuous" {
                        plan.next_wave_at.clear();
                        plan.current_activity = "Постоянный 24/7 режим включён".to_owned();
                    } else {
                        plan.next_wave_at.clear();
                        plan.current_activity = "Гибридный ежедневный режим".to_owned();
                    }
                    plan.activity_updated_at = now_iso.clone();
                    plan.action_log.push(PlanActionEntry {
                        at: now_iso,
                        kind: "mode".to_owned(),
                        text: if norm == "continuous" {
                            "Переключён на постоянный режим 24/7".to_owned()
                        } else {
                            "Переключён на гибридный режим".to_owned()
                        },
                    });
                    let len = plan.action_log.len();
                    if len > 40 {
                        plan.action_log.drain(0..len - 40);
                    }
                }
                PlanChange::DailyTime(time) => {
                    let now = Local::now();
                    let minimum = parse_rfc3339_utc(&plan.last_session_at)
                        .map(|t| t.with_timezone(&Local) + Duration::hours(18))
                        .unwrap_or(now);
                    let mut earliest = now.max(minimum);
                    if plan.last_session_date == now.date_naive().to_string()
                        && earliest.date_naive() == now.date_naive()
                    {
                        earliest = now
                            .date_naive()
                            .succ_opt()
                            .and_then(|date| date.and_hms_opt(0, 0, 0))
                            .and_then(|t| Local.from_local_datetime(&t).earliest())
                            .ok_or_else(stale)?;
                    }
                    plan.daily_time = time.format("%H:%M").to_string();
                    plan.next_session_at = next_fixed_time(time, earliest).ok_or_else(stale)?;
                }
            }
            Ok(((), true))
        })
        .map_err(|error| error.to_string())
    }

    pub fn due_plans(
        &self,
        now_utc: Option<DateTime<Utc>>,
        today: Option<&str>,
    ) -> Result<Vec<PlanRecord>, String> {
        let current = now_utc.unwrap_or_else(Utc::now);
        let today_str = today.map(str::to_owned).unwrap_or_else(|| {
            current
                .with_timezone(&Local)
                .date_naive()
                .format("%Y-%m-%d")
                .to_string()
        });
        let mut due = Vec::new();
        for plan in self.unfinished()? {
            if plan.paused || plan.pause_after || plan.status == "paused" || !plan.auto_continue {
                continue;
            }
            if !plan.auto_retry_after.trim().is_empty() && plan.auto_retry_date == today_str {
                if let Some(retry_at) = parse_rfc3339_utc(&plan.auto_retry_after) {
                    if current < retry_at {
                        continue;
                    }
                }
            }
            if plan.run_mode == "continuous" {
                if !plan.next_wave_at.trim().is_empty() {
                    if let Some(next_at) = parse_rfc3339_utc(&plan.next_wave_at) {
                        if current < next_at {
                            continue;
                        }
                    }
                }
                due.push(plan);
                continue;
            }
            if plan.last_session_date == today_str {
                continue;
            }
            if !plan.next_session_at.trim().is_empty() {
                let next_at = parse_rfc3339_utc(&plan.next_session_at)
                    .ok_or_else(|| "Проверьте время следующего сеанса.".to_owned())?;
                if current < next_at {
                    continue;
                }
            }
            due.push(plan);
        }
        Ok(due)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmupCheckpoint {
    pub device_id: String,
    pub account_login: String,
    pub reason: String,
    pub code: String,
    pub message: String,
    pub resumed: bool,
    pub created_at: String,
}

impl Serialize for WarmupCheckpoint {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("WarmupCheckpoint", 7)?;
        state.serialize_field("device_id", &self.device_id)?;
        state.serialize_field("account_login", &self.account_login)?;
        state.serialize_field("reason", &self.reason)?;
        state.serialize_field("code", &self.code)?;
        state.serialize_field("message", &self.message)?;
        state.serialize_field("resumed", &self.resumed)?;
        state.serialize_field("created_at", &self.created_at)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for WarmupCheckpoint {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let object = value
            .as_object()
            .ok_or_else(|| de_err::<D::Error>("checkpoint must be an object"))?;
        Ok(Self {
            device_id: optional_string::<D::Error>(object, "device_id", "")?,
            account_login: optional_string::<D::Error>(object, "account_login", "")?,
            reason: optional_string::<D::Error>(object, "reason", "")?,
            code: optional_string::<D::Error>(object, "code", "")?,
            message: optional_string::<D::Error>(object, "message", "")?,
            resumed: optional_bool::<D::Error>(object, "resumed", false)?,
            created_at: optional_string::<D::Error>(object, "created_at", "")?,
        })
    }
}

pub fn checkpoint_path(base_dir: &Path, device_id: &str) -> PathBuf {
    let source = if device_id.is_empty() {
        "device"
    } else {
        device_id.trim()
    };
    let mut safe = String::new();
    let mut in_run = false;
    for ch in source.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
            safe.push(ch);
            in_run = false;
        } else if !in_run {
            safe.push('_');
            in_run = true;
        }
    }
    let safe = if safe.is_empty() {
        "device".to_owned()
    } else {
        safe
    };
    base_dir.join(format!("warmup_pause_{safe}.json"))
}

pub fn write_checkpoint(
    base_dir: &Path,
    device_id: &str,
    account_login: &str,
    reason: &str,
    code: &str,
    message: &str,
) -> Result<(), String> {
    let path = checkpoint_path(base_dir, device_id);
    let checkpoint = WarmupCheckpoint {
        device_id: device_id.to_owned(),
        account_login: account_login.to_owned(),
        reason: reason.to_owned(),
        code: code.to_owned(),
        message: message.to_owned(),
        resumed: false,
        created_at: now_rfc3339(Utc::now()),
    };
    let bytes = serde_json::to_vec(&checkpoint).map_err(|_| CHECKPOINT_WRITE_ERROR.to_owned())?;
    write_atomic(&path, &bytes).map_err(|_| CHECKPOINT_WRITE_ERROR.to_owned())
}

pub fn get_checkpoint(base_dir: &Path, device_id: &str) -> Option<WarmupCheckpoint> {
    let path = checkpoint_path(base_dir, device_id);
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

pub fn mark_checkpoint_resumed(base_dir: &Path, device_id: &str) -> bool {
    let path = checkpoint_path(base_dir, device_id);
    let Some(mut checkpoint) = get_checkpoint(base_dir, device_id) else {
        return false;
    };
    checkpoint.resumed = true;
    let Ok(bytes) = serde_json::to_vec(&checkpoint) else {
        return false;
    };
    write_atomic(&path, &bytes).is_ok()
}

pub fn consume_checkpoint_resumed(base_dir: &Path, device_id: &str) -> bool {
    let path = checkpoint_path(base_dir, device_id);
    let Some(mut checkpoint) = get_checkpoint(base_dir, device_id) else {
        return false;
    };
    if !checkpoint.resumed {
        return false;
    }
    checkpoint.resumed = false;
    if let Ok(bytes) = serde_json::to_vec(&checkpoint) {
        let _ = write_atomic(&path, &bytes);
    }
    true
}

pub fn clear_checkpoint(base_dir: &Path, device_id: &str) {
    let path = checkpoint_path(base_dir, device_id);
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn day_rules_progress_and_scale_to_30_days() {
        let first = get_day_rule(0, 30);
        assert_eq!(first.day, 1);
        assert_eq!(first.phase, "day1_init");
        assert_eq!(first.search_count, 2);
        assert_eq!(first.scroll_cycles, 2);
        assert_eq!(first.session_minutes, 4);
        assert!(!first.visit_news && !first.visit_youtube && !first.visit_maps);
        assert!(first.require_login_flow);
        assert!(!first.visit_gmail && !first.visit_play_store);

        assert_eq!(get_day_rule(1, 0).day, 1);
        assert_eq!(get_day_rule(1, 0).phase, "day1_init");

        let day2 = get_day_rule(2, 30);
        assert_eq!(day2.phase, "search_and_news");
        assert_eq!(
            (day2.search_count, day2.scroll_cycles, day2.session_minutes),
            (4, 4, 7)
        );
        assert!(day2.visit_news && !day2.visit_youtube && !day2.visit_maps);
        assert_eq!(get_day_rule(3, 30).phase, "search_and_news");

        let day4 = get_day_rule(4, 30);
        assert_eq!(day4.phase, "multi_service");
        assert_eq!(
            (day4.search_count, day4.scroll_cycles, day4.session_minutes),
            (4, 5, 10)
        );
        assert!(day4.visit_news && day4.visit_youtube && day4.visit_maps);
        assert!(!day4.visit_gmail && !day4.visit_play_store);
        assert_eq!(get_day_rule(5, 30).phase, "multi_service");

        let day6 = get_day_rule(6, 30);
        assert_eq!(day6.phase, "trust_building");
        assert_eq!(
            (day6.search_count, day6.scroll_cycles, day6.session_minutes),
            (6, 6, 12)
        );
        assert!(day6.visit_gmail && !day6.visit_play_store);
        let day14 = get_day_rule(14, 30);
        assert_eq!(day14.day, 14);
        assert_eq!(day14.phase, "trust_building");

        let day15 = get_day_rule(15, 30);
        assert_eq!(day15.phase, "long_term_retention");
        assert_eq!(
            (
                day15.search_count,
                day15.scroll_cycles,
                day15.session_minutes
            ),
            (6, 6, 14)
        );
        assert!(day15.visit_gmail && day15.visit_play_store);

        for day in 1..=30 {
            let rule = get_day_rule(day, 30);
            assert_eq!(rule.day, day);
            let expected_phase = match day {
                1 => "day1_init",
                2..=3 => "search_and_news",
                4..=5 => "multi_service",
                6..=14 => "trust_building",
                _ => "long_term_retention",
            };
            assert_eq!(rule.phase, expected_phase, "day {day}");
        }
        let clamped = get_day_rule(99, 30);
        assert_eq!(clamped.day, 30);
        assert_eq!(clamped.phase, "long_term_retention");
    }

    #[test]
    fn plan_store_enforces_cooldown_region_lock_and_device_binding() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("google_warmup_plans.json");
        let store = PlanStore::new(&path);
        assert_eq!(store.path(), path.as_path());

        let (day, rule, already) = store
            .prepare_session(
                "acc-1",
                "USB1",
                "US",
                7,
                "android_settings",
                true,
                true,
                true,
                false,
                Some("2026-12-15"),
            )
            .unwrap();
        assert_eq!(day, 1);
        assert_eq!(rule.phase, "day1_init");
        assert!(!already);
        assert!(path.is_file());
        let plan = store.get("acc-1").unwrap().unwrap();
        assert_eq!(plan.account_entry_id, "acc-1");
        assert_eq!(plan.device_id, "USB1");
        assert_eq!(plan.region, "US");
        assert_eq!(plan.target_days, 7);
        assert_eq!(plan.completed_days, 0);
        assert_eq!(plan.status, "active");
        assert!(!plan.paused);
        assert!(plan.auto_continue);

        let recorded = store
            .record_session(
                "acc-1",
                "USB1",
                "US",
                7,
                1,
                "day1_init",
                false,
                "android_settings",
                true,
                true,
                Some("2026-12-15"),
            )
            .unwrap();
        assert_eq!(recorded.completed_days, 1);
        assert_eq!(recorded.status, "active");
        assert_eq!(recorded.history.len(), 1);
        assert_eq!(recorded.history[0].day, 1);
        let next_at = DateTime::parse_from_rfc3339(&recorded.next_session_at).unwrap();
        assert!(next_at.with_timezone(&Utc) >= Utc::now() + Duration::hours(17));

        let cooldown = store
            .prepare_session(
                "acc-1",
                "USB1",
                "US",
                7,
                "android_settings",
                true,
                true,
                true,
                false,
                Some("2026-12-15"),
            )
            .unwrap_err();
        assert_eq!(cooldown, PlanError::Probe("WARMUP_DAY_COOLDOWN"));

        let region_locked = store
            .prepare_session(
                "acc-1",
                "USB1",
                "CA",
                7,
                "android_settings",
                true,
                true,
                true,
                false,
                Some("2026-12-16"),
            )
            .unwrap_err();
        assert_eq!(region_locked, PlanError::Probe("WARMUP_REGION_LOCKED"));

        let device_locked = store
            .prepare_session(
                "acc-1",
                "USB2",
                "US",
                7,
                "android_settings",
                true,
                true,
                true,
                false,
                Some("2026-12-16"),
            )
            .unwrap_err();
        assert_eq!(device_locked, PlanError::Probe("WARMUP_DEVICE_MISMATCH"));

        let (day2, rule2, already2) = store
            .prepare_session(
                "acc-1",
                "USB1",
                "US",
                7,
                "android_settings",
                true,
                true,
                true,
                false,
                Some("2026-12-16"),
            )
            .unwrap();
        assert_eq!(day2, 2);
        assert_eq!(rule2.phase, "search_and_news");
        assert!(!already2);
    }

    #[test]
    fn plan_pause_cancel_restart_and_due_plans() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("google_warmup_plans.json");
        let store = PlanStore::new(&path);

        store
            .prepare_session(
                "acc-1",
                "USB1",
                "US",
                5,
                "android_settings",
                true,
                true,
                true,
                false,
                Some("2026-12-15"),
            )
            .unwrap();
        store
            .record_session(
                "acc-1",
                "USB1",
                "US",
                5,
                1,
                "day1_init",
                false,
                "android_settings",
                true,
                true,
                Some("2026-12-15"),
            )
            .unwrap();

        let paused = store.set_paused("acc-1", true).unwrap().unwrap();
        assert!(paused.paused);
        let err = store
            .prepare_session(
                "acc-1",
                "USB1",
                "US",
                5,
                "android_settings",
                true,
                true,
                true,
                false,
                Some("2026-12-16"),
            )
            .unwrap_err();
        assert_eq!(err, PlanError::Probe("WARMUP_PLAN_PAUSED"));

        let forced = store
            .prepare_session(
                "acc-1",
                "USB1",
                "US",
                5,
                "android_settings",
                true,
                true,
                true,
                true,
                Some("2026-12-16"),
            )
            .unwrap();
        assert_eq!(forced.0, 2);

        let resumed = store.set_paused("acc-1", false).unwrap().unwrap();
        assert!(!resumed.paused);

        let cancelled = store.cancel_plan("acc-1").unwrap().unwrap();
        assert_eq!(cancelled.status, "cancelled");
        assert!(!cancelled.auto_continue);
        assert!(!cancelled.paused);
        assert!(cancelled.next_session_at.is_empty());
        assert!(store.set_paused("acc-1", true).unwrap().is_none());
        assert!(store.cancel_plan("missing").unwrap().is_none());

        let restarted = store
            .prepare_session(
                "acc-1",
                "USB1",
                "US",
                5,
                "android_settings",
                true,
                true,
                true,
                false,
                Some("2026-12-17"),
            )
            .unwrap();
        assert_eq!(restarted.0, 1);
        assert!(!restarted.2);
        assert_eq!(store.get("acc-1").unwrap().unwrap().completed_days, 0);

        let recorded = store
            .record_session(
                "acc-1",
                "USB1",
                "US",
                5,
                1,
                "day1_init",
                false,
                "android_settings",
                true,
                true,
                Some("2026-12-17"),
            )
            .unwrap();
        assert_eq!(recorded.completed_days, 1);

        let fixture = json!({
            "due": {
                "account_entry_id": "due",
                "region": "US",
                "device_id": "USB-DUE",
                "target_days": 5,
                "auth_route": "android_settings",
                "strict_env": true,
                "tg_notify": true,
                "auto_continue": true,
                "paused": false,
                "next_session_at": "2026-12-16T10:00:00Z",
                "completed_days": 1,
                "last_session_date": "2026-12-15",
                "last_session_at": "2026-12-15T10:00:00Z",
                "status": "active",
                "history": []
            },
            "future": {
                "account_entry_id": "future",
                "region": "US",
                "device_id": "USB-FUTURE",
                "target_days": 5,
                "next_session_at": "2026-12-17T10:00:00Z",
                "completed_days": 1,
                "last_session_date": "2026-12-15",
                "status": "active"
            },
            "paused": {
                "account_entry_id": "paused",
                "region": "US",
                "device_id": "USB-PAUSED",
                "target_days": 5,
                "paused": true,
                "next_session_at": "2026-12-15T10:00:00Z",
                "completed_days": 1,
                "last_session_date": "2026-12-14"
            },
            "manual": {
                "account_entry_id": "manual",
                "region": "US",
                "device_id": "USB-MANUAL",
                "target_days": 5,
                "auto_continue": false,
                "next_session_at": "2026-12-15T10:00:00Z",
                "completed_days": 1,
                "last_session_date": "2026-12-14"
            },
            "today": {
                "account_entry_id": "today",
                "region": "US",
                "device_id": "USB-TODAY",
                "target_days": 5,
                "next_session_at": "2026-12-15T10:00:00Z",
                "completed_days": 1,
                "last_session_date": "2026-12-16"
            },
            "finished": {
                "account_entry_id": "finished",
                "region": "US",
                "device_id": "USB-DONE",
                "target_days": 2,
                "completed_days": 2,
                "last_session_date": "2026-12-14"
            },
            "stopped": {
                "account_entry_id": "stopped",
                "region": "US",
                "device_id": "USB-STOP",
                "target_days": 2,
                "completed_days": 1,
                "status": "cancelled"
            }
        });
        std::fs::write(&path, serde_json::to_vec_pretty(&fixture).unwrap()).unwrap();
        let now = DateTime::parse_from_rfc3339("2026-12-16T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let due = store.due_plans(Some(now), Some("2026-12-16")).unwrap();
        let ids: Vec<_> = due
            .iter()
            .map(|plan| plan.account_entry_id.as_str())
            .collect();
        assert_eq!(ids, vec!["due"]);
        assert_eq!(due[0].device_id, "USB-DUE");

        std::fs::write(&path, b"not json").unwrap();
        assert!(store.get("due").unwrap_err().contains("прочитать"));
        std::fs::write(&path, b"[]").unwrap();
        assert!(store.get("due").unwrap_err().contains("Формат"));
        std::fs::write(&path, b"{\"x\": true}").unwrap();
        assert!(store.unfinished().unwrap_err().contains("Формат"));

        let invalid = json!({
            "": {
                "account_entry_id": "",
                "region": "US",
                "device_id": "USB",
                "target_days": 5,
                "completed_days": 0
            }
        });
        std::fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(store.unfinished().unwrap_err().contains("некорректные"));
    }

    #[test]
    fn checkpoint_write_get_mark_consume_clear() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let device = "usb 1/2:3";

        assert_eq!(
            checkpoint_path(base, device),
            base.join("warmup_pause_usb_1_2_3.json")
        );
        assert_eq!(
            checkpoint_path(base, ""),
            base.join("warmup_pause_device.json")
        );
        assert_eq!(
            checkpoint_path(base, "   "),
            base.join("warmup_pause_device.json")
        );
        assert_eq!(
            checkpoint_path(base, "  Pixel_8.USB-1  "),
            base.join("warmup_pause_Pixel_8.USB-1.json")
        );

        assert!(get_checkpoint(base, device).is_none());
        assert!(!mark_checkpoint_resumed(base, device));
        assert!(!consume_checkpoint_resumed(base, device));

        let nested = base.join("nested").join("store");
        write_checkpoint(
            &nested,
            device,
            "user@example.com",
            "captcha",
            "WARMUP_CAPTCHA",
            "Подтвердите вход вручную",
        )
        .unwrap();
        let checkpoint = get_checkpoint(&nested, device).unwrap();
        assert_eq!(checkpoint.device_id, device);
        assert_eq!(checkpoint.account_login, "user@example.com");
        assert_eq!(checkpoint.reason, "captcha");
        assert_eq!(checkpoint.code, "WARMUP_CAPTCHA");
        assert_eq!(checkpoint.message, "Подтвердите вход вручную");
        assert!(!checkpoint.resumed);
        assert!(DateTime::parse_from_rfc3339(&checkpoint.created_at).is_ok());

        let raw: Value =
            serde_json::from_slice(&std::fs::read(checkpoint_path(&nested, device)).unwrap())
                .unwrap();
        for key in [
            "device_id",
            "account_login",
            "reason",
            "code",
            "message",
            "resumed",
            "created_at",
        ] {
            assert!(raw.get(key).is_some(), "missing key {key}");
        }

        assert!(mark_checkpoint_resumed(&nested, device));
        assert!(get_checkpoint(&nested, device).unwrap().resumed);
        assert!(consume_checkpoint_resumed(&nested, device));
        assert!(!get_checkpoint(&nested, device).unwrap().resumed);
        assert!(!consume_checkpoint_resumed(&nested, device));

        assert!(mark_checkpoint_resumed(&nested, device));
        clear_checkpoint(&nested, device);
        assert!(get_checkpoint(&nested, device).is_none());
        clear_checkpoint(&nested, device);

        let blocker = base.join("blocker");
        std::fs::write(&blocker, b"file").unwrap();
        assert!(write_checkpoint(&blocker, "dev", "a", "r", "c", "m").is_err());
    }

    #[test]
    fn saved_plans_schema_compatibility() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("google_warmup_plans.json");
        let store = PlanStore::new(&path);
        store
            .prepare_session(
                "acc-entry",
                "USB1",
                "US",
                4,
                "android_settings",
                true,
                true,
                false,
                false,
                Some("2026-12-15"),
            )
            .unwrap();
        store
            .record_session(
                "acc-entry",
                "USB1",
                "US",
                4,
                1,
                "day1_init",
                false,
                "android_settings",
                true,
                true,
                Some("2026-12-15"),
            )
            .unwrap();

        let data: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let root = data.as_object().unwrap();
        assert_eq!(root.len(), 1);
        let plan = root.get("acc-entry").unwrap();
        assert!(plan.is_object());
        assert!(plan["completed_days"].is_u64());
        assert!(plan["target_days"].is_u64());
        assert!(plan["device_id"].is_string());
        assert!(plan["status"].is_string());
        assert!(plan["paused"].is_boolean());
        assert!(plan["auto_continue"].is_boolean());
        assert!(plan["last_session_date"].is_string());
        assert!(plan["last_session_at"].is_string());
        assert!(plan["next_session_at"].is_string());
        let history = plan["history"].as_array().unwrap();
        assert_eq!(history.len(), 1);
        for key in ["day", "date", "phase", "at"] {
            assert!(history[0].get(key).is_some(), "missing history key {key}");
        }
        assert_eq!(history[0]["day"], 1);
        assert_eq!(history[0]["phase"], "day1_init");

        let minimal = json!({
            "legacy": {
                "device_id": "USB-LEGACY",
                "completed_days": 2,
                "target_days": 4,
                "last_session_date": "2026-12-15",
                "next_session_at": "2026-12-16T12:30:00Z",
                "history": [{"day": 1, "date": "2026-12-14"}]
            }
        });
        std::fs::write(&path, serde_json::to_vec(&minimal).unwrap()).unwrap();
        let legacy = store.get("legacy").unwrap().unwrap();
        assert_eq!(legacy.account_entry_id, "legacy");
        assert_eq!(legacy.auth_route, "android_settings");
        assert!(legacy.strict_env && legacy.tg_notify && legacy.auto_continue);
        assert!(!legacy.paused);
        assert_eq!(legacy.status, "active");
        assert_eq!(legacy.history[0].phase, "");
        assert_eq!(store.unfinished().unwrap().len(), 1);
    }

    #[test]
    fn tracks_region_checks_topics_retries_and_completed_plans() {
        let dir = tempfile::tempdir().unwrap();
        let store = PlanStore::new(dir.path().join("plans.json"));
        let id = "11111111111111111111111111111111";
        let _ = store
            .prepare_session(
                id,
                "DEV1",
                "DE",
                2,
                "android_settings",
                true,
                true,
                true,
                false,
                Some("2026-12-20"),
            )
            .unwrap();
        let (updated, prev) = store
            .record_region_check(
                id,
                "RU",
                "Russia",
                "mismatch",
                "",
                false,
                Some("2026-12-20"),
            )
            .unwrap()
            .unwrap();
        assert_eq!(prev, "");
        assert_eq!(updated.region_status.detected_code, "RU");
        assert!(!updated.region_status.matches_target);
        assert_eq!(updated.region_history.len(), 1);

        let (updated2, prev2) = store
            .record_region_check(id, "DE", "Germany", "ok", "", false, Some("2026-12-21"))
            .unwrap()
            .unwrap();
        assert_eq!(prev2, "RU");
        assert!(updated2.region_status.matches_target);
        assert_eq!(updated2.region_history.len(), 2);

        store
            .record_used_topics(id, &["ETF Sparplan".into(), "Kfz Versicherung".into()])
            .unwrap();
        assert_eq!(store.get(id).unwrap().unwrap().used_topics.len(), 2);

        let r1 = store.record_auto_retry(id, None).unwrap().unwrap();
        assert_eq!(r1.auto_retry_count, 1);
        store.clear_auto_retry(id).unwrap();
        assert_eq!(store.get(id).unwrap().unwrap().auto_retry_count, 0);

        let _ = store
            .record_session(
                id,
                "DEV1",
                "DE",
                2,
                2,
                "search_and_news",
                false,
                "android_settings",
                true,
                true,
                Some("2026-12-21"),
            )
            .unwrap();
        assert_eq!(store.unfinished().unwrap().len(), 0);
        assert_eq!(store.completed().unwrap().len(), 1);
    }

    #[test]
    fn continuous_mode_waves_action_log_and_legacy_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("google_warmup_plans.json");
        let id = "11223344556677889900aabbccddeeff";
        // Legacy JSON without run_mode defaults cleanly to hybrid.
        let legacy = format!(
            r#"{{"{id}":{{"account_entry_id":"{id}","region":"DE","device_id":"USB1","target_days":7,"completed_days":2,"status":"active"}}}}"#
        );
        std::fs::write(&path, legacy).unwrap();
        let store = PlanStore::new(&path);
        let p = store.get(id).unwrap().unwrap();
        assert_eq!(p.run_mode, "hybrid");

        // Switching to continuous mode allows multi-wave scheduling.
        store
            .apply_change(&p, PlanChange::RunMode("continuous".into()))
            .unwrap();
        let (day, _, done) = store
            .prepare_session_with_mode(
                id,
                "USB1",
                "DE",
                7,
                "android_settings",
                true,
                true,
                true,
                false,
                "continuous",
                Some("2026-12-27"),
            )
            .unwrap();
        assert_eq!(day, 3);
        assert!(!done);

        // Waves progress and advance completed_days only once daily quota is reached.
        let (p1, day_done1) = store
            .record_wave_progress(
                id,
                "USB1",
                "DE",
                7,
                3,
                "wave",
                2,
                "2099-01-01T00:00:00Z",
                "Пауза отдыха",
                "Волна 1/2",
                "android_settings",
                true,
                true,
                Some("2026-12-27"),
            )
            .unwrap();
        assert!(!day_done1);
        assert_eq!(p1.waves_today, 1);
        assert_eq!(p1.completed_days, 2);
        // Not due yet because next_wave_at is in the future.
        let now = Utc::now();
        assert!(store
            .due_plans(Some(now), Some("2026-12-27"))
            .unwrap()
            .is_empty());

        let (p2, day_done2) = store
            .record_wave_progress(
                id,
                "USB1",
                "DE",
                7,
                3,
                "wave",
                2,
                "2020-01-01T00:00:00Z",
                "Ночной сон",
                "Волна 2/2",
                "android_settings",
                true,
                true,
                Some("2026-12-27"),
            )
            .unwrap();
        assert!(day_done2);
        assert_eq!(p2.completed_days, 3);
        assert_eq!(
            store
                .due_plans(Some(now), Some("2026-12-27"))
                .unwrap()
                .len(),
            1
        );

        // Action log caps cleanly at 40 entries.
        for i in 0..45 {
            store
                .set_activity(id, "Тест", None, Some("info"), Some(&format!("entry {i}")))
                .unwrap();
        }
        assert_eq!(store.get(id).unwrap().unwrap().action_log.len(), 40);
    }

    #[test]
    fn daily_target_waves_is_deterministic_per_day_and_varies_across_days() {
        let acc = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            daily_target_waves(acc, "2026-12-27", 1, false),
            daily_target_waves(acc, "2026-12-27", 1, false)
        );
        let mut seen = std::collections::BTreeSet::new();
        for day in 1..=20 {
            let date = format!("2026-12-{day:02}");
            let g = daily_target_waves(acc, &date, 5, false);
            let ig = daily_target_waves(acc, &date, 7, true);
            assert!((3..=6).contains(&g), "google day 5 got {g}");
            assert!((3..=6).contains(&ig), "ig day 7 got {ig}");
            seen.insert(g);
        }
        assert!(seen.len() >= 2, "expected day-to-day wave count variation");
        assert!((2..=4).contains(&daily_target_waves(acc, "2026-12-27", 1, false)));
        assert!((2..=4).contains(&daily_target_waves(acc, "2026-12-27", 2, true)));
    }
}
