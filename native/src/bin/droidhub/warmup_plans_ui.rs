//! Интерфейс многодневных планов прогрева Google и выбора аккаунта из Хранилища.

use super::chrome;
use chrono::{DateTime, Local, NaiveDate, NaiveTime};
use droidhub_core::google_warmup_store::{PlanChange, PlanRecord, PlanStore};
use eframe::egui::{self, RichText};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const STATE_RUNNING: &str = "Выполняется";
const STATE_QUEUED: &str = "В очереди";
const STATE_ATTENTION: &str = "Требует внимания";
const STATE_PAUSED: &str = "На паузе";
const STATE_PAUSE_AFTER: &str = "Пауза после сеанса";
const STATE_COOLDOWN: &str = "Сегодня выполнено";
const STATE_WAITING: &str = "Ожидает запуска";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PlanAction {
    RunDay {
        account_entry_id: String,
        device_id: String,
        region: String,
        target_days: u32,
        auth_route: String,
        strict_env: bool,
        tg_notify: bool,
    },
    CheckRegion {
        account_entry_id: String,
        device_id: String,
        region: String,
        submit_appeal: bool,
        tg_notify: bool,
    },
    OpenRun(String),
    StopRun(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveRun {
    run_id: String,
    status: String,
    step_id: Option<String>,
    step_status: Option<String>,
    code: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct FinishedRun {
    run_id: String,
    status: String,
    code: Option<String>,
    finished_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StepEvent {
    pub step_id: Option<String>,
    pub status: String,
    pub code: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct RunStatus {
    live: Option<LiveRun>,
    finished: Option<FinishedRun>,
    events: Vec<StepEvent>,
}

impl RunStatus {
    pub(super) fn is_live(&self) -> bool {
        self.live.is_some()
    }

    fn needs_attention(&self) -> bool {
        self.finished.as_ref().is_some_and(|run| {
            matches!(run.status.as_str(), "failed" | "partial")
                && run.code.as_deref() != Some("WARMUP_DAY_COOLDOWN")
        })
    }

    pub(super) fn failed_today(&self, today: NaiveDate) -> bool {
        self.needs_attention()
            && self
                .finished
                .as_ref()
                .and_then(|run| timestamp_local_date(run.finished_at))
                == Some(today)
    }

    pub(super) fn report_run(&self) -> Option<&str> {
        self.live
            .as_ref()
            .map(|run| run.run_id.as_str())
            .or_else(|| self.finished.as_ref().map(|run| run.run_id.as_str()))
    }

    fn live_run_id(&self) -> Option<&str> {
        self.live.as_ref().map(|run| run.run_id.as_str())
    }
}

fn timestamp_local_date(ts: i64) -> Option<NaiveDate> {
    if ts <= 0 {
        return None;
    }
    let utc = if ts >= 10_000_000_000 {
        DateTime::from_timestamp_millis(ts)
    } else {
        DateTime::from_timestamp(ts, 0)
    }?;
    Some(utc.with_timezone(&Local).date_naive())
}

fn open_journal_readonly(path: &Path) -> Result<Option<Connection>, String> {
    match path.try_exists() {
        Ok(false) => return Ok(None),
        Ok(true) => {}
        Err(_) => return Err("Не удалось проверить журнал запусков.".to_owned()),
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| "Не удалось открыть журнал запусков.".to_owned())?;
    let _ = db.busy_timeout(Duration::from_millis(200));
    Ok(Some(db))
}

fn query_status(
    db: &Connection,
    account_entry_id: &str,
    device_id: &str,
) -> Result<RunStatus, String> {
    let err = |_| "Не удалось прочитать журнал запусков.".to_owned();
    let live_row: Option<(String, String)> = db
        .query_row(
            "SELECT r.run_id, r.status
             FROM runs r JOIN run_targets t ON t.run_id = r.run_id
             WHERE r.scenario = 'google_warmup'
               AND r.status IN ('queued', 'running')
               AND json_valid(r.params)
               AND json_extract(r.params, '$.account_entry_id') = ?1
               AND t.device_id = ?2
             ORDER BY (r.status = 'running') DESC, r.created_at DESC, r.run_id DESC
             LIMIT 1",
            rusqlite::params![account_entry_id, device_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(err)?;

    let live = if let Some((run_id, status)) = live_row {
        let step: Option<(Option<String>, String, Option<String>)> = db
            .query_row(
                "SELECT step_id, status, code FROM run_events
                 WHERE run_id = ?1 AND device_id = ?2
                 ORDER BY cursor DESC LIMIT 1",
                rusqlite::params![&run_id, device_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(err)?;
        let (step_id, step_status, code) = match step {
            Some((id, st, code)) => (id, Some(st), code),
            None => (None, None, None),
        };
        Some(LiveRun {
            run_id,
            status,
            step_id,
            step_status,
            code,
        })
    } else {
        None
    };

    let finished_row: Option<(String, String, Option<String>, i64)> = db
        .query_row(
            "SELECT r.run_id, t.status,
                    CASE WHEN json_valid(t.result)
                              AND json_type(t.result, '$.code') = 'text'
                         THEN json_extract(t.result, '$.code') END,
                    COALESCE(
                        (SELECT MAX(e.created_at) FROM run_events e
                         WHERE e.run_id = r.run_id AND e.device_id = t.device_id),
                        r.created_at
                    )
             FROM runs r JOIN run_targets t ON t.run_id = r.run_id
             WHERE r.scenario = 'google_warmup'
               AND r.status NOT IN ('queued', 'running')
               AND json_valid(r.params)
               AND json_extract(r.params, '$.account_entry_id') = ?1
               AND t.device_id = ?2
             ORDER BY r.created_at DESC, r.run_id DESC
             LIMIT 1",
            rusqlite::params![account_entry_id, device_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(err)?;

    let finished = if let Some((run_id, status, result_code, finished_at)) = finished_row {
        let code = match result_code {
            Some(code) => Some(code),
            None => event_code(db, &run_id, device_id)?,
        };
        Some(FinishedRun {
            run_id,
            status,
            code,
            finished_at,
        })
    } else {
        None
    };

    let events = match live
        .as_ref()
        .map(|r| r.run_id.as_str())
        .or_else(|| finished.as_ref().map(|r| r.run_id.as_str()))
    {
        Some(run_id) => load_run_events(db, run_id, Some(device_id))?,
        None => Vec::new(),
    };

    Ok(RunStatus {
        live,
        finished,
        events,
    })
}

pub(super) fn load_run_events(
    db: &Connection,
    run_id: &str,
    device_id: Option<&str>,
) -> Result<Vec<StepEvent>, String> {
    let err = |_| "Не удалось прочитать историю шагов.".to_owned();
    let mut out = Vec::new();
    if let Some(device_id) = device_id {
        let mut stmt = db
            .prepare(
                "SELECT step_id, status, code, created_at
                 FROM run_events
                 WHERE run_id = ?1 AND device_id = ?2
                 ORDER BY cursor ASC
                 LIMIT 120",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(rusqlite::params![run_id, device_id], |row| {
                Ok(StepEvent {
                    step_id: row.get(0)?,
                    status: row.get(1)?,
                    code: row.get(2)?,
                    created_at: row.get(3)?,
                })
            })
            .map_err(err)?;
        for row in rows {
            out.push(row.map_err(err)?);
        }
    } else {
        let mut stmt = db
            .prepare(
                "SELECT step_id, status, code, created_at
                 FROM run_events
                 WHERE run_id = ?1
                 ORDER BY cursor ASC
                 LIMIT 120",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(rusqlite::params![run_id], |row| {
                Ok(StepEvent {
                    step_id: row.get(0)?,
                    status: row.get(1)?,
                    code: row.get(2)?,
                    created_at: row.get(3)?,
                })
            })
            .map_err(err)?;
        for row in rows {
            out.push(row.map_err(err)?);
        }
    }
    Ok(out)
}

pub(super) fn format_event_time(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let utc = if ts >= 10_000_000_000 {
        DateTime::from_timestamp_millis(ts)
    } else {
        DateTime::from_timestamp(ts, 0)
    };
    utc.map(|t| t.with_timezone(&Local).format("%H:%M:%S").to_string())
        .unwrap_or_default()
}

pub(super) fn render_step_timeline(
    ui: &mut egui::Ui,
    events: &[StepEvent],
    id_salt: impl std::hash::Hash,
    max_height: f32,
) {
    if events.is_empty() {
        ui.weak("Шаги этого запуска ещё не записаны.");
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt(id_salt)
        .max_height(max_height)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let total = events.len();
            for (idx, ev) in events.iter().enumerate() {
                let (dot_text, dot_color, state_text) = match ev.status.as_str() {
                    "succeeded" | "ok" => ("✓", chrome::colors().good, "выполнено"),
                    "failed" | "error" => ("×", chrome::colors().error, "ошибка"),
                    "cancelled" => ("×", chrome::colors().warning, "отменено"),
                    "skipped" => ("–", chrome::colors().muted, "пропущено"),
                    "running" | "started" => ("●", chrome::colors().accent, "выполняется"),
                    "queued" => ("○", chrome::colors().muted, "в очереди"),
                    _ => ("•", chrome::colors().muted, ev.status.as_str()),
                };
                let step_label = ev
                    .step_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(super::history::step_title)
                    .unwrap_or("Этап запуска");
                let time_str = format_event_time(ev.created_at);
                let fill = if idx + 1 == total && ev.status == "running" {
                    chrome::colors().control
                } else {
                    chrome::colors().inset
                };
                egui::Frame::new()
                    .fill(fill)
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(dot_text)
                                    .font(chrome::bold(ui, 13.))
                                    .color(dot_color),
                            );
                            ui.label(
                                RichText::new(step_label)
                                    .font(chrome::bold(ui, 13.))
                                    .color(chrome::colors().text),
                            );
                            ui.label(RichText::new(state_text).size(11.5).color(dot_color));
                            if !time_str.is_empty() {
                                chrome::trailing(ui, |ui| {
                                    ui.label(
                                        RichText::new(&time_str)
                                            .font(egui::FontId::monospace(11.5))
                                            .color(chrome::colors().muted),
                                    );
                                });
                            }
                        });
                        if let Some(code) = ev.code.as_deref().filter(|c| !c.is_empty()) {
                            let detail = super::history::explanation(code);
                            let note_color = if ev.status == "failed" || ev.status == "error" {
                                chrome::colors().error
                            } else {
                                chrome::colors().muted
                            };
                            ui.label(RichText::new(detail).size(12.).color(note_color));
                        }
                    });
                if idx + 1 < total {
                    ui.add_space(4.);
                }
            }
        });
}

fn event_code(db: &Connection, run_id: &str, device_id: &str) -> Result<Option<String>, String> {
    db.query_row(
        "SELECT code FROM run_events
         WHERE run_id = ?1 AND device_id = ?2 AND code IS NOT NULL
         ORDER BY cursor DESC LIMIT 1",
        rusqlite::params![run_id, device_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(|_| "Не удалось прочитать события запуска.".to_owned())
}

pub(super) fn read_statuses(
    journal_path: &Path,
    plans: &[PlanRecord],
) -> Result<Vec<RunStatus>, String> {
    let Some(db) = open_journal_readonly(journal_path)? else {
        return Ok(vec![RunStatus::default(); plans.len()]);
    };
    let mut out = Vec::with_capacity(plans.len());
    for plan in plans {
        out.push(query_status(&db, &plan.account_entry_id, &plan.device_id)?);
    }
    Ok(out)
}

fn format_timestamp(value: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(value.trim()).ok().map(|time| {
        time.with_timezone(&Local)
            .format("%d.%m.%Y %H:%M")
            .to_string()
    })
}

fn format_date(value: &str) -> Option<String> {
    NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
        .ok()
        .map(|date| date.format("%d.%m.%Y").to_string())
}

fn last_session_text(plan: &PlanRecord) -> String {
    format_timestamp(&plan.last_session_at)
        .or_else(|| format_date(&plan.last_session_date))
        .unwrap_or_else(|| "ещё не было".to_owned())
}

fn is_paused(plan: &PlanRecord) -> bool {
    plan.paused || plan.status == "paused"
}

fn next_session_text(plan: &PlanRecord) -> String {
    if is_paused(plan) || plan.pause_after || !plan.auto_continue {
        return "—".to_owned();
    }
    format_timestamp(&plan.next_session_at).unwrap_or_else(|| "при подключении".to_owned())
}

fn current_day(plan: &PlanRecord) -> u32 {
    if plan.target_days == 0 {
        return plan.completed_days.saturating_add(1);
    }
    plan.completed_days.saturating_add(1).min(plan.target_days)
}

fn region_label(code: &str) -> &str {
    match code {
        "US" => "США",
        "BG" => "Болгария",
        "DE" => "Германия",
        "NL" => "Нидерланды",
        "GB" => "Великобритания",
        "FR" => "Франция",
        "IT" => "Италия",
        "ES" => "Испания",
        "PL" => "Польша",
        "TR" => "Турция",
        "KZ" => "Казахстан",
        "FI" => "Финляндия",
        "SE" => "Швеция",
        "CA" => "Канада",
        "JP" => "Япония",
        "SG" => "Сингапур",
        "AU" => "Австралия",
        other => other,
    }
}

fn days_word(n: u32) -> &'static str {
    match (n % 100, n % 10) {
        (11..=14, _) => "дней",
        (_, 1) => "день",
        (_, 2..=4) => "дня",
        _ => "дней",
    }
}

fn state_label(plan: &PlanRecord, status: &RunStatus, today: &str) -> &'static str {
    if let Some(live) = &status.live {
        if live.status == "running" {
            return if plan.pause_after {
                STATE_PAUSE_AFTER
            } else {
                STATE_RUNNING
            };
        }
        return STATE_QUEUED;
    }
    if is_paused(plan) {
        return STATE_PAUSED;
    }
    if plan.pause_after {
        return STATE_PAUSE_AFTER;
    }
    if status.needs_attention() {
        return STATE_ATTENTION;
    }
    if !today.is_empty() && plan.last_session_date == today {
        return STATE_COOLDOWN;
    }
    STATE_WAITING
}

fn state_priority(plan: &PlanRecord, status: &RunStatus, today: &str, blocker: bool) -> u8 {
    if status.needs_attention() && status.live.is_none() {
        return 0;
    }
    if blocker && status.live.is_none() && !is_paused(plan) && !plan.pause_after {
        return 1;
    }
    if let Some(live) = &status.live {
        return if live.status == "running" { 2 } else { 3 };
    }
    if is_paused(plan) || plan.pause_after {
        return 6;
    }
    if !today.is_empty() && plan.last_session_date == today {
        return 5;
    }
    4
}

fn state_color(state: &str) -> egui::Color32 {
    match state {
        STATE_RUNNING => chrome::colors().accent,
        STATE_ATTENTION => chrome::colors().warning,
        STATE_PAUSE_AFTER | STATE_QUEUED => chrome::colors().accent,
        _ => chrome::colors().muted,
    }
}

fn live_step_text(status: &RunStatus) -> Option<String> {
    let live = status.live.as_ref()?;
    if live.status == "queued" {
        return Some("В очереди на телефон".to_owned());
    }
    if let Some(step) = live.step_id.as_deref() {
        let label = super::history::step_title(step);
        if live.step_status.as_deref() == Some("failed") {
            if let Some(code) = live.code.as_deref() {
                return Some(format!("{label}: {}", super::history::explanation(code)));
            }
        }
        return Some(label.to_owned());
    }
    Some("Подготовка сеанса".to_owned())
}

fn finished_reason(status: &RunStatus) -> Option<&'static str> {
    let run = status.finished.as_ref()?;
    if !status.needs_attention() {
        return None;
    }
    Some(
        run.code
            .as_deref()
            .map(super::history::explanation)
            .unwrap_or("Сеанс завершился с ошибкой."),
    )
}

fn device_name(plan: &PlanRecord, devices: &[Value], alias: &impl Fn(&str) -> String) -> String {
    let named = alias(&plan.device_id);
    if !named.trim().is_empty() {
        return named.trim().to_owned();
    }
    if let Some(model) = devices
        .iter()
        .find(|row| row["serial"].as_str() == Some(plan.device_id.as_str()))
        .and_then(|row| row["model"].as_str())
        .filter(|m| !m.trim().is_empty())
    {
        return model.trim().to_owned();
    }
    let tail: String = plan
        .device_id
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if tail.is_empty() {
        "Телефон".to_owned()
    } else {
        format!("Телефон · {tail}")
    }
}

fn device_is_ready(device_id: &str, devices: &[Value]) -> bool {
    devices.iter().any(|row| {
        row["serial"].as_str() == Some(device_id) && row["status"].as_str() == Some("ready")
    })
}

fn duplicate_index(rows: &[PlanRow], row_index: usize) -> Option<usize> {
    let target = &rows[row_index].plan;
    let same: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, other)| {
            other.plan.device_id == target.device_id && other.plan.region == target.region
        })
        .map(|(i, _)| i)
        .collect();
    if same.len() <= 1 {
        None
    } else {
        same.iter().position(|&i| i == row_index).map(|i| i + 1)
    }
}

struct PlanRow {
    plan: PlanRecord,
    status: RunStatus,
}

enum PlanConfirm {
    StopRun {
        expected: PlanRecord,
        run_id: String,
        device: String,
    },
    End {
        expected: PlanRecord,
        device: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DetailTab {
    Control,
    Steps,
    Days,
}

impl Default for DetailTab {
    fn default() -> Self {
        Self::Control
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListScope {
    Active,
    Completed,
}

impl Default for ListScope {
    fn default() -> Self {
        Self::Active
    }
}

fn region_badge(plan: &PlanRecord) -> (String, egui::Color32) {
    let rs = &plan.region_status;
    let target = if plan.region.is_empty() {
        "?"
    } else {
        plan.region.as_str()
    };
    if rs.state == "appeal_submitted" {
        let from = if rs.detected_code.is_empty() {
            "?".to_owned()
        } else {
            rs.detected_code.clone()
        };
        return (
            format!("Заявка: {from} → {target}"),
            chrome::colors().accent,
        );
    }
    if rs.state == "appeal_failed" {
        return (
            format!("Заявка не прошла ({target})"),
            chrome::colors().warning,
        );
    }
    if rs.matches_target && !rs.detected_code.is_empty() {
        return (
            format!("Регион: {} ✓", rs.detected_code),
            chrome::colors().good,
        );
    }
    if !rs.detected_code.is_empty() {
        return (
            format!("Регион: {} ≠ {target}", rs.detected_code),
            chrome::colors().warning,
        );
    }
    ("Регион: не проверен".to_owned(), chrome::colors().muted)
}

pub(super) struct WarmupPlansPanel {
    plans_path: PathBuf,
    journal_path: PathBuf,
    rows: Vec<PlanRow>,
    completed_count: usize,
    active_count: usize,
    scope: ListScope,
    selected: Option<String>,
    narrow_show_list: bool,
    detail_tab: DetailTab,
    error: Option<String>,
    auto_error: Option<String>,
    load_error: Option<String>,
    status_error: Option<String>,
    confirm: Option<PlanConfirm>,
    editing_time: Option<(String, String, Option<String>)>,
    auto_blockers: BTreeMap<String, String>,
    next_refresh: Option<Instant>,
}

impl Default for WarmupPlansPanel {
    fn default() -> Self {
        Self::new(PlanStore::default_path(), super::runner::path())
    }
}

pub(super) struct PlanSummary {
    pub account_entry_id: String,
    pub title: String,
    pub device: String,
    pub state: &'static str,
    pub subtitle: String,
    pub completed_days: u32,
    pub target_days: u32,
    pub priority: u8,
    pub is_live: bool,
    pub is_paused: bool,
    pub needs_attention: bool,
    pub region_badge_text: String,
    pub region_badge_color: egui::Color32,
    pub state_color: egui::Color32,
}

impl WarmupPlansPanel {
    pub(super) fn poll_and_summaries(
        &mut self,
        ctx: &egui::Context,
        devices: &[Value],
        alias: &impl Fn(&str) -> String,
    ) -> Vec<PlanSummary> {
        self.poll(ctx);
        let today = Local::now().date_naive().format("%Y-%m-%d").to_string();
        self.rows
            .iter()
            .enumerate()
            .map(|(idx, row)| {
                let plan = &row.plan;
                let state = state_label(plan, &row.status, &today);
                let dev = device_name(plan, devices, alias);
                let suffix = duplicate_index(&self.rows, idx)
                    .map(|n| format!(" #{n}"))
                    .unwrap_or_default();
                let region = region_label(&plan.region);
                let device = format!("{dev}{suffix}");
                let title = if region.is_empty() {
                    "Прогрев Google".to_owned()
                } else {
                    format!("Прогрев Google · {region}")
                };
                let blocker = self.auto_blockers.get(&plan.account_entry_id);
                let subtitle = if let Some(step) = live_step_text(&row.status) {
                    format!("День {} · {step}", current_day(plan))
                } else if let Some(reason) =
                    blocker.filter(|_| !is_paused(plan) && !plan.pause_after)
                {
                    reason.clone()
                } else if let Some(reason) = finished_reason(&row.status) {
                    reason.to_owned()
                } else if is_paused(plan) {
                    "На паузе".to_owned()
                } else if plan.pause_after {
                    "Пауза после сеанса".to_owned()
                } else if !today.is_empty() && plan.last_session_date == today {
                    let next = next_session_text(plan);
                    if next == "—" {
                        "Сегодня выполнено".to_owned()
                    } else {
                        format!("Следующий: {next}")
                    }
                } else if !plan.auto_continue {
                    "Запуск вручную".to_owned()
                } else {
                    format!("Следующий: {}", next_session_text(plan))
                };
                let (region_badge_text, region_badge_color) = region_badge(plan);
                let has_blocker = blocker.is_some()
                    && !is_paused(plan)
                    && !plan.pause_after
                    && row.status.live.is_none();
                let needs_attention =
                    (row.status.needs_attention() && row.status.live.is_none()) || has_blocker;
                let priority = state_priority(plan, &row.status, &today, blocker.is_some());
                let state_col = if has_blocker {
                    chrome::colors().warning
                } else {
                    state_color(state)
                };
                PlanSummary {
                    account_entry_id: plan.account_entry_id.clone(),
                    title,
                    device,
                    state,
                    subtitle,
                    completed_days: plan.completed_days,
                    target_days: plan.target_days,
                    priority,
                    is_live: row.status.is_live(),
                    is_paused: is_paused(plan) || plan.pause_after,
                    needs_attention,
                    region_badge_text,
                    region_badge_color,
                    state_color: state_col,
                }
            })
            .collect()
    }

    pub(super) fn panel_errors(&self) -> Vec<&str> {
        [
            self.load_error.as_deref(),
            self.status_error.as_deref(),
            self.auto_error.as_deref(),
            self.error.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    pub(super) fn show_plan_inspector(
        &mut self,
        ui: &mut egui::Ui,
        account_entry_id: &str,
        busy: bool,
        devices: &[Value],
        alias: &impl Fn(&str) -> String,
    ) -> Option<PlanAction> {
        if self.selected.as_deref() != Some(account_entry_id) {
            self.selected = Some(account_entry_id.to_owned());
            self.editing_time = None;
        }
        let today = Local::now().date_naive().format("%Y-%m-%d").to_string();
        let mut action = self.details_panel(ui, busy, devices, alias, &today, false);
        if let Some(confirmed) = self.show_confirm_modal(ui.ctx()) {
            action = Some(confirmed);
        }
        action
    }

    pub fn new(plans_path: PathBuf, journal_path: PathBuf) -> Self {
        Self {
            plans_path,
            journal_path,
            rows: Vec::new(),
            completed_count: 0,
            active_count: 0,
            scope: ListScope::Active,
            selected: None,
            narrow_show_list: false,
            detail_tab: DetailTab::Control,
            error: None,
            auto_error: None,
            load_error: None,
            status_error: None,
            confirm: None,
            editing_time: None,
            auto_blockers: BTreeMap::new(),
            next_refresh: None,
        }
    }

    pub fn refresh(&mut self) {
        let store = PlanStore::new(&self.plans_path);
        let active = match store.unfinished() {
            Ok(plans) => {
                self.load_error = None;
                plans
            }
            Err(message) => {
                self.rows.clear();
                self.active_count = 0;
                self.completed_count = 0;
                self.selected = None;
                self.confirm = None;
                self.editing_time = None;
                self.load_error = Some(message);
                return;
            }
        };
        let completed = store.completed().unwrap_or_default();
        self.active_count = active.len();
        self.completed_count = completed.len();
        let plans = match self.scope {
            ListScope::Active => active,
            ListScope::Completed => completed,
        };

        let statuses = match read_statuses(&self.journal_path, &plans) {
            Ok(statuses) => {
                self.status_error = None;
                statuses
            }
            Err(message) => {
                self.status_error = Some(message);
                vec![RunStatus::default(); plans.len()]
            }
        };

        let today = Local::now().date_naive().format("%Y-%m-%d").to_string();
        let mut rows: Vec<PlanRow> = plans
            .into_iter()
            .zip(statuses)
            .map(|(plan, status)| PlanRow { plan, status })
            .collect();
        rows.sort_by(|a, b| {
            let pa = state_priority(
                &a.plan,
                &a.status,
                &today,
                self.auto_blockers.contains_key(&a.plan.account_entry_id),
            );
            let pb = state_priority(
                &b.plan,
                &b.status,
                &today,
                self.auto_blockers.contains_key(&b.plan.account_entry_id),
            );
            pa.cmp(&pb)
                .then_with(|| a.plan.device_id.cmp(&b.plan.device_id))
                .then_with(|| a.plan.account_entry_id.cmp(&b.plan.account_entry_id))
        });
        self.rows = rows;
        if let Some(selected) = &self.selected {
            if !self
                .rows
                .iter()
                .any(|row| &row.plan.account_entry_id == selected)
            {
                self.selected = None;
                self.narrow_show_list = true;
            }
        }
    }

    pub fn set_error(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.error = if message.trim().is_empty() {
            None
        } else {
            Some(message)
        };
    }

    pub fn set_auto_error(&mut self, error: Option<String>) {
        self.auto_error = error.filter(|msg| !msg.trim().is_empty());
    }

    pub fn set_auto_blockers(&mut self, blockers: BTreeMap<String, String>) {
        self.auto_blockers = blockers;
    }

    pub fn leave(&mut self) {
        self.confirm = None;
        self.editing_time = None;
    }

    pub fn select_account(&mut self, account_entry_id: String) {
        self.refresh();
        self.selected = self
            .rows
            .iter()
            .any(|row| row.plan.account_entry_id == account_entry_id)
            .then_some(account_entry_id);
        self.narrow_show_list = self.selected.is_none();
        self.detail_tab = DetailTab::Control;
        self.editing_time = None;
    }

    pub fn includes_run(&self, run_id: &str) -> bool {
        self.rows
            .iter()
            .any(|row| row.status.live_run_id() == Some(run_id))
    }

    pub fn has_content(&self) -> bool {
        self.active_count > 0
            || self.completed_count > 0
            || !self.rows.is_empty()
            || self.load_error.is_some()
            || self.auto_error.is_some()
            || self.status_error.is_some()
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if self.next_refresh.is_none_or(|next| now >= next) {
            self.refresh();
            self.next_refresh = Some(now + Duration::from_secs(2));
        }
        if let Some(next) = self.next_refresh {
            let wait = next
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(50));
            ctx.request_repaint_after(wait);
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        allowed: bool,
        busy: bool,
        devices: &[Value],
        alias: impl Fn(&str) -> String,
    ) -> Option<PlanAction> {
        if !allowed {
            return None;
        }
        self.poll(ui.ctx());
        if !self.has_content() {
            return None;
        }

        let mut action = None;
        chrome::surface().show(ui, |ui| {
            ui.set_width(ui.available_width());
            chrome::toolbar(ui, |ui| {
                ui.label(RichText::new("Планы прогрева").font(chrome::bold(ui, 16.5)));
                if self.completed_count > 0 || self.scope == ListScope::Completed {
                    let prev_scope = self.scope;
                    let active_badge = self.active_count.to_string();
                    let completed_badge = self.completed_count.to_string();
                    chrome::segmented(
                        ui,
                        &mut self.scope,
                        &[
                            (ListScope::Active, "Активные", Some(active_badge.as_str())),
                            (
                                ListScope::Completed,
                                "Завершённые",
                                Some(completed_badge.as_str()),
                            ),
                        ],
                    );
                    if self.scope != prev_scope {
                        self.selected = None;
                        self.refresh();
                    }
                } else if !self.rows.is_empty() {
                    ui.weak(format!("{}", self.rows.len()));
                }
                chrome::trailing(ui, |ui| {
                    if ui.small_button("Обновить").clicked() {
                        self.refresh();
                    }
                });
            });
            for message in [
                self.load_error.as_deref(),
                self.status_error.as_deref(),
                self.auto_error.as_deref(),
                self.error.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                ui.colored_label(chrome::colors().error, message);
            }
            if self.rows.is_empty() {
                return;
            }

            let today = Local::now().date_naive().format("%Y-%m-%d").to_string();
            let wide = ui.available_width() >= 760.;
            if wide && self.selected.is_none() {
                self.selected = self.rows.first().map(|r| r.plan.account_entry_id.clone());
            }

            if wide {
                let left_w = (ui.available_width() * 0.42).clamp(270., 390.);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.;
                    ui.vertical(|ui| {
                        ui.set_width(left_w);
                        self.plan_list(ui, devices, &alias, &today);
                    });
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        action = self.details_panel(ui, busy, devices, &alias, &today, false);
                    });
                });
            } else if self.selected.is_some() && !self.narrow_show_list {
                action = self.details_panel(ui, busy, devices, &alias, &today, true);
            } else {
                self.plan_list(ui, devices, &alias, &today);
            }
        });

        if let Some(confirmed) = self.show_confirm_modal(ui.ctx()) {
            action = Some(confirmed);
        }
        action
    }

    fn plan_list(
        &mut self,
        ui: &mut egui::Ui,
        devices: &[Value],
        alias: &impl Fn(&str) -> String,
        today: &str,
    ) {
        let mut clicked = None;
        for (idx, row) in self.rows.iter().enumerate() {
            let plan = &row.plan;
            let state = state_label(plan, &row.status, today);
            let dev = device_name(plan, devices, alias);
            let suffix = duplicate_index(&self.rows, idx)
                .map(|n| format!(" #{n}"))
                .unwrap_or_default();
            let region = region_label(&plan.region);
            let title = if region.is_empty() {
                format!("{dev}{suffix}")
            } else {
                format!("{dev}{suffix} · {region}")
            };
            let is_selected = self.selected.as_deref() == Some(plan.account_entry_id.as_str());
            let blocker = self.auto_blockers.get(&plan.account_entry_id);
            let subtitle = if let Some(step) = live_step_text(&row.status) {
                format!("День {} · {step}", current_day(plan))
            } else if let Some(reason) = blocker.filter(|_| !is_paused(plan) && !plan.pause_after) {
                if let Some(err_reason) = finished_reason(&row.status) {
                    format!("{err_reason} · {reason}")
                } else {
                    reason.clone()
                }
            } else if let Some(reason) = finished_reason(&row.status) {
                reason.to_owned()
            } else if is_paused(plan) {
                "Приостановлено вручную".to_owned()
            } else if plan.pause_after {
                "Остановится после текущего сеанса".to_owned()
            } else if !today.is_empty() && plan.last_session_date == today {
                let next = next_session_text(plan);
                if next == "—" {
                    "Следующий запуск вручную".to_owned()
                } else {
                    format!("Следующий: {next}")
                }
            } else if !plan.auto_continue {
                "Запуск вручную".to_owned()
            } else {
                format!("Следующий: {}", next_session_text(plan))
            };

            let fill = if is_selected {
                chrome::colors().control
            } else {
                egui::Color32::TRANSPARENT
            };
            let frame = egui::Frame::new()
                .fill(fill)
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(10, 8));
            let resp = frame
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    chrome::toolbar(ui, |ui| {
                        ui.label(RichText::new(&title).font(chrome::bold(ui, 13.5)));
                        chrome::trailing(ui, |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{}/{} дн.",
                                    plan.completed_days, plan.target_days
                                ))
                                .font(egui::FontId::monospace(12.))
                                .color(chrome::colors().muted),
                            );
                        });
                    });
                    ui.horizontal_wrapped(|ui| {
                        let tag_color = if blocker.is_some()
                            && !is_paused(plan)
                            && !plan.pause_after
                            && row.status.live.is_none()
                        {
                            chrome::colors().warning
                        } else {
                            state_color(state)
                        };
                        ui.label(RichText::new(state).size(12.).color(tag_color));
                        ui.label(
                            RichText::new(subtitle)
                                .size(12.)
                                .color(chrome::colors().muted),
                        );
                    });
                    let (reg_text, reg_color) = region_badge(plan);
                    ui.label(RichText::new(reg_text).size(11.5).color(reg_color));
                })
                .response
                .interact(egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                clicked = Some(plan.account_entry_id.clone());
            }
            if idx + 1 < self.rows.len() {
                ui.add_space(2.);
            }
        }
        if let Some(id) = clicked {
            self.selected = Some(id);
            self.narrow_show_list = false;
            self.editing_time = None;
        }
    }

    fn details_panel(
        &mut self,
        ui: &mut egui::Ui,
        busy: bool,
        devices: &[Value],
        alias: &impl Fn(&str) -> String,
        today: &str,
        narrow: bool,
    ) -> Option<PlanAction> {
        let Some(row_index) = self.selected.as_deref().and_then(|id| {
            self.rows
                .iter()
                .position(|row| row.plan.account_entry_id == id)
        }) else {
            ui.weak("Выберите план в списке.");
            return None;
        };

        let plan = self.rows[row_index].plan.clone();
        let status = self.rows[row_index].status.clone();
        let dev = device_name(&plan, devices, alias);
        let suffix = duplicate_index(&self.rows, row_index)
            .map(|n| format!(" #{n}"))
            .unwrap_or_default();
        let heading = format!("{dev}{suffix}");
        let state = state_label(&plan, &status, today);
        let blocker = self.auto_blockers.get(&plan.account_entry_id).cloned();
        let ready = device_is_ready(&plan.device_id, devices);
        let paused = is_paused(&plan);
        let live = status.live.is_some();
        let done_today = !today.is_empty() && plan.last_session_date == today;
        let run_id = status.report_run().map(str::to_owned);
        let live_id = status.live_run_id().map(str::to_owned);
        let mut action = None;

        chrome::toolbar(ui, |ui| {
            if narrow && ui.button("← Все планы").clicked() {
                self.narrow_show_list = true;
            }
            ui.label(RichText::new(&heading).font(chrome::bold(ui, 16.5)));
            if !plan.region.trim().is_empty() {
                ui.weak(region_label(&plan.region));
            }
            chrome::trailing(ui, |ui| {
                ui.label(
                    RichText::new(state)
                        .font(chrome::bold(ui, 12.5))
                        .color(state_color(state)),
                );
            });
        });
        ui.add_space(6.);
        let frac = if plan.target_days > 0 {
            plan.completed_days as f32 / plan.target_days as f32
        } else {
            0.
        };
        let progress_label = if let Some(step) = live_step_text(&status) {
            format!(
                "Выполнено {} из {} {} · Сейчас день {} ({step})",
                plan.completed_days,
                plan.target_days,
                days_word(plan.target_days),
                current_day(&plan)
            )
        } else {
            format!(
                "Выполнено {} из {} {}",
                plan.completed_days,
                plan.target_days,
                days_word(plan.target_days)
            )
        };
        chrome::progress_bar(ui, frac, &progress_label);
        if let Some(reason) = blocker.filter(|_| !paused && !plan.pause_after && !live) {
            ui.add_space(4.);
            ui.colored_label(chrome::colors().warning, reason);
        }
        if let Some(reason) = finished_reason(&status).filter(|_| !live) {
            ui.add_space(2.);
            ui.colored_label(
                chrome::colors().warning,
                format!("Последний сеанс: {reason}"),
            );
        }
        if !live && !ready {
            ui.add_space(2.);
            ui.weak("Телефон сейчас не подключён по USB.");
        }
        let (reg_text, reg_color) = region_badge(&plan);
        ui.add_space(4.);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(reg_text).strong().color(reg_color));
            if let Some(checked) = format_timestamp(&plan.region_status.checked_at) {
                ui.weak(format!("проверен {checked}"));
            }
            if !plan.region_status.appeal_note.is_empty() {
                ui.weak(format!("· {}", plan.region_status.appeal_note));
            }
        });

        ui.add_space(6.);
        let steps_label = if status.events.is_empty() {
            "История шагов".to_owned()
        } else {
            format!("История шагов ({})", status.events.len())
        };
        chrome::segmented(
            ui,
            &mut self.detail_tab,
            &[
                (DetailTab::Control, "Управление", None),
                (DetailTab::Steps, steps_label.as_str(), None),
                (DetailTab::Days, "По дням", None),
            ],
        );
        ui.add_space(6.);

        match self.detail_tab {
            DetailTab::Steps => {
                render_step_timeline(
                    ui,
                    &status.events,
                    ("warmup-steps", &plan.account_entry_id),
                    280.,
                );
            }
            DetailTab::Days => {
                if plan.history.is_empty() && plan.region_history.is_empty() {
                    ui.weak("Завершённых дней пока нет.");
                } else {
                    egui::ScrollArea::vertical()
                        .id_salt(("warmup-days", &plan.account_entry_id))
                        .max_height(210.)
                        .show(ui, |ui| {
                            for entry in plan.history.iter().rev().take(60) {
                                let date =
                                    format_date(&entry.date).unwrap_or_else(|| entry.date.clone());
                                ui.label(format!("День {} · {date}", entry.day));
                            }
                            if !plan.region_history.is_empty() {
                                ui.add_space(6.);
                                ui.weak("История региона Google:");
                                for rh in plan.region_history.iter().rev().take(20) {
                                    let date =
                                        format_date(&rh.date).unwrap_or_else(|| rh.date.clone());
                                    let label = if rh.code.is_empty() {
                                        "не распознан".to_owned()
                                    } else {
                                        rh.code.clone()
                                    };
                                    ui.weak(format!("{date} · {label} ({})", rh.state));
                                }
                            }
                        });
                }
            }
            DetailTab::Control => {
                ui.label(format!("Последний сеанс: {}", last_session_text(&plan)));
                ui.horizontal_wrapped(|ui| {
                    let next_text = if paused {
                        "На паузе".to_owned()
                    } else if plan.pause_after {
                        "Пауза после сеанса".to_owned()
                    } else if !plan.auto_continue {
                        "Только вручную".to_owned()
                    } else {
                        next_session_text(&plan)
                    };
                    ui.label(format!("Следующий сеанс: {next_text}"));
                    if plan.auto_continue
                        && !paused
                        && self
                            .editing_time
                            .as_ref()
                            .is_none_or(|(id, _, _)| id != &plan.account_entry_id)
                        && ui.small_button("Изменить время").clicked()
                    {
                        let initial = if plan.daily_time.trim().is_empty() {
                            "10:00".to_owned()
                        } else {
                            plan.daily_time.clone()
                        };
                        self.editing_time = Some((plan.account_entry_id.clone(), initial, None));
                    }
                });

                if let Some((edit_id, draft, err)) = self.editing_time.as_mut() {
                    if edit_id == &plan.account_entry_id {
                        let mut close_edit = false;
                        let mut save_time = None;
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Ежедневно после");
                            ui.add(
                                egui::TextEdit::singleline(draft)
                                    .hint_text("ЧЧ:ММ")
                                    .desired_width(68.),
                            );
                            if ui.button("Сохранить").clicked() {
                                match NaiveTime::parse_from_str(draft.trim(), "%H:%M") {
                                    Ok(time) => save_time = Some(time),
                                    Err(_) => {
                                        *err = Some("Введите время в формате ЧЧ:ММ.".to_owned())
                                    }
                                }
                            }
                            if ui.button("Отмена").clicked() {
                                close_edit = true;
                            }
                        });
                        if let Some(message) = err.as_deref() {
                            ui.colored_label(chrome::colors().error, message);
                        }
                        if let Some(time) = save_time {
                            match PlanStore::new(&self.plans_path)
                                .apply_change(&plan, PlanChange::DailyTime(time))
                            {
                                Ok(()) => {
                                    self.set_error("");
                                    close_edit = true;
                                    self.refresh();
                                }
                                Err(message) => {
                                    *err = Some(message);
                                }
                            }
                        }
                        if close_edit {
                            self.editing_time = None;
                        }
                    }
                }

                ui.add_space(6.);
                ui.horizontal_wrapped(|ui| {
                    let can_run = !busy
                        && !live
                        && !paused
                        && !done_today
                        && self.status_error.is_none()
                        && ready;
                    if ui
                        .add_enabled(can_run, chrome::primary("Запустить день"))
                        .clicked()
                    {
                        action = Some(PlanAction::RunDay {
                            account_entry_id: plan.account_entry_id.clone(),
                            device_id: plan.device_id.clone(),
                            region: plan.region.clone(),
                            target_days: plan.target_days,
                            auth_route: plan.auth_route.clone(),
                            strict_env: plan.strict_env,
                            tg_notify: plan.tg_notify,
                        });
                    }

                    if live {
                        let (label, target_paused, after_session) = if plan.pause_after {
                            ("Снять паузу после сеанса", false, false)
                        } else {
                            ("Пауза после сеанса", true, true)
                        };
                        if ui.button(label).clicked() {
                            match PlanStore::new(&self.plans_path).apply_change(
                                &plan,
                                PlanChange::Pause {
                                    paused: target_paused,
                                    after_session,
                                },
                            ) {
                                Ok(()) => {
                                    self.set_error("");
                                    self.refresh();
                                }
                                Err(message) => self.set_error(message),
                            }
                        }
                        if let Some(id) = live_id.clone() {
                            if ui.add(chrome::destructive("Остановить сеанс…")).clicked()
                            {
                                self.confirm = Some(PlanConfirm::StopRun {
                                    expected: plan.clone(),
                                    run_id: id,
                                    device: heading.clone(),
                                });
                            }
                        }
                    } else {
                        let (label, target_paused) = if paused || plan.pause_after {
                            ("Возобновить", false)
                        } else {
                            ("Пауза", true)
                        };
                        if ui.button(label).clicked() {
                            match PlanStore::new(&self.plans_path).apply_change(
                                &plan,
                                PlanChange::Pause {
                                    paused: target_paused,
                                    after_session: false,
                                },
                            ) {
                                Ok(()) => {
                                    self.set_error("");
                                    self.refresh();
                                }
                                Err(message) => self.set_error(message),
                            }
                        }
                        if ui.button("Завершить план…").clicked() {
                            self.confirm = Some(PlanConfirm::End {
                                expected: plan.clone(),
                                device: heading.clone(),
                            });
                        }
                    }

                    if ui
                        .add_enabled(
                            !busy && !live && ready,
                            egui::Button::new("Проверить регион"),
                        )
                        .clicked()
                    {
                        action = Some(PlanAction::CheckRegion {
                            account_entry_id: plan.account_entry_id.clone(),
                            device_id: plan.device_id.clone(),
                            region: plan.region.clone(),
                            submit_appeal: false,
                            tg_notify: plan.tg_notify,
                        });
                    }
                    let is_completed =
                        plan.status == "completed" || plan.completed_days >= plan.target_days;
                    if is_completed
                        && !plan.region_status.matches_target
                        && ui
                            .add_enabled(
                                !busy && !live && ready,
                                egui::Button::new("Подать заявку на смену"),
                            )
                            .clicked()
                    {
                        action = Some(PlanAction::CheckRegion {
                            account_entry_id: plan.account_entry_id.clone(),
                            device_id: plan.device_id.clone(),
                            region: plan.region.clone(),
                            submit_appeal: true,
                            tg_notify: plan.tg_notify,
                        });
                    }

                    if ui
                        .add_enabled(
                            run_id.is_some(),
                            egui::Button::new(if live {
                                "Открыть текущий сеанс"
                            } else {
                                "Открыть отчёт"
                            }),
                        )
                        .clicked()
                    {
                        if let Some(id) = run_id {
                            action = Some(PlanAction::OpenRun(id));
                        }
                    }
                });
            }
        }
        action
    }

    fn show_confirm_modal(&mut self, ctx: &egui::Context) -> Option<PlanAction> {
        let (title, body, button_text, is_stop) = match self.confirm.as_ref()? {
            PlanConfirm::StopRun {
                expected, device, ..
            } => (
                "Остановить текущий сеанс?",
                format!(
                    "Телефон: {device}\nПрогресс: {} из {} {}. Текущий сеанс будет остановлен.",
                    expected.completed_days,
                    expected.target_days,
                    days_word(expected.target_days)
                ),
                "Остановить сеанс",
                true,
            ),
            PlanConfirm::End { expected, device } => (
                "Завершить план прогрева?",
                format!(
                    "Телефон: {device}\nПрогресс: {} из {} {}. Будущие автоматические запуски отменятся.",
                    expected.completed_days,
                    expected.target_days,
                    days_word(expected.target_days)
                ),
                "Завершить план",
                false,
            ),
        };

        let mut decision = None;
        let modal = chrome::modal("warmup-plan-confirm").show(ctx, |ui| {
            ui.set_width(390.);
            ui.label(RichText::new(title).font(chrome::bold(ui, 17.)));
            ui.add_space(6.);
            ui.label(body);
            ui.add_space(10.);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(chrome::destructive(button_text)).clicked() {
                    decision = Some(true);
                }
                if ui.button("Отмена").clicked() {
                    decision = Some(false);
                }
            });
        });
        if decision.is_none() && modal.should_close() {
            decision = Some(false);
        }
        match decision {
            Some(true) => {
                let confirm = self.confirm.take()?;
                if is_stop {
                    if let PlanConfirm::StopRun {
                        expected, run_id, ..
                    } = confirm
                    {
                        let still_live = self.rows.iter().any(|row| {
                            row.plan == expected
                                && row.status.live_run_id() == Some(run_id.as_str())
                        });
                        if still_live {
                            return Some(PlanAction::StopRun(run_id));
                        }
                        self.set_error("Состояние сеанса изменилось. Проверьте план.");
                        self.refresh();
                    }
                } else if let PlanConfirm::End { expected, .. } = confirm {
                    match PlanStore::new(&self.plans_path).apply_change(&expected, PlanChange::End)
                    {
                        Ok(()) => {
                            self.set_error("");
                            if self.selected.as_deref() == Some(expected.account_entry_id.as_str())
                            {
                                self.selected = None;
                            }
                            self.refresh();
                        }
                        Err(message) => {
                            self.set_error(message);
                            self.refresh();
                        }
                    }
                }
                None
            }
            Some(false) => {
                self.confirm = None;
                None
            }
            None => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccountEntry {
    id: String,
    title: String,
    folder: String,
    display: String,
}

fn safe_account_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty()
        || trimmed.contains('@')
        || trimmed
            .split(|c: char| !c.is_ascii_hexdigit())
            .any(|part| part.len() >= 32)
    {
        "Аккаунт".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn account_entries(value: &Value) -> Vec<AccountEntry> {
    let mut entries = value["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let id = row["id"].as_str()?.to_owned();
            let title = row["title"].as_str()?.to_owned();
            let folder = row["folder"].as_str()?.to_owned();
            if id.is_empty() || folder == "Прокси" {
                return None;
            }
            let safe = safe_account_title(&title);
            Some(AccountEntry {
                id,
                title: safe,
                folder,
                display: String::new(),
            })
        })
        .collect::<Vec<_>>();
    entries.sort_by(|a, b| {
        (a.folder != "Google")
            .cmp(&(b.folder != "Google"))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut totals: BTreeMap<(String, String), usize> = BTreeMap::new();
    for entry in &entries {
        *totals
            .entry((entry.folder.clone(), entry.title.to_lowercase()))
            .or_insert(0) += 1;
    }
    let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();
    for entry in &mut entries {
        let key = (entry.folder.clone(), entry.title.to_lowercase());
        let total = totals.get(&key).copied().unwrap_or(1);
        let idx = seen.entry(key).or_insert(0);
        *idx += 1;
        entry.display = if total > 1 {
            format!("{} · {} ({})", entry.folder, entry.title, *idx)
        } else {
            format!("{} · {}", entry.folder, entry.title)
        };
    }
    entries
}

pub(super) struct VaultAccountPicker {
    open: bool,
    entries: Vec<AccountEntry>,
    error: Option<String>,
    query: String,
    selected: Option<String>,
}

impl VaultAccountPicker {
    fn from_result(result: Result<Value, String>) -> Self {
        let (entries, error) = match result {
            Ok(value) => (account_entries(&value), None),
            Err(message) => (Vec::new(), Some(message)),
        };
        Self {
            open: true,
            entries,
            error,
            query: String::new(),
            selected: None,
        }
    }

    pub fn open_disk(vault_path: &Path) -> Self {
        Self::from_result(droidhub_core::vault::list(vault_path))
    }

    pub fn open_demo(demo: &droidhub_core::vault::DemoVault) -> Self {
        Self::from_result(demo.list())
    }

    #[cfg(test)]
    fn filtered(&self) -> Vec<&AccountEntry> {
        let query = self.query.trim().to_lowercase();
        self.entries
            .iter()
            .filter(|entry| {
                query.is_empty()
                    || entry.display.to_lowercase().contains(&query)
                    || entry.title.to_lowercase().contains(&query)
                    || entry.folder.to_lowercase().contains(&query)
            })
            .collect()
    }

    pub fn label_for(&self, id: &str) -> Option<String> {
        self.entries
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.display.clone())
    }

    pub fn show(&mut self, ctx: &egui::Context) -> (bool, Option<String>) {
        if !self.open {
            return (false, None);
        }
        let mut cancel = false;
        let mut picked: Option<String> = None;
        let entries = &self.entries;
        let selected = &mut self.selected;
        let query = &mut self.query;
        let error = self.error.as_deref();
        let modal = chrome::modal("vault-account-picker").show(ctx, |ui| {
            ui.set_width(460.);
            ui.label(RichText::new("Выбор аккаунта").font(chrome::bold(ui, 17.5)));
            ui.add_space(6.);
            if let Some(message) = error {
                ui.colored_label(chrome::colors().error, message);
            }
            ui.add(
                egui::TextEdit::singleline(query)
                    .hint_text("Поиск по названию или папке")
                    .desired_width(ui.available_width()),
            );
            ui.add_space(6.);
            let needle = query.trim().to_lowercase();
            let mut clicked: Option<String> = None;
            egui::ScrollArea::vertical()
                .id_salt("vault-account-picker-list")
                .max_height(280.)
                .show(ui, |ui| {
                    let mut shown = 0usize;
                    for entry in entries.iter() {
                        if !needle.is_empty()
                            && !entry.display.to_lowercase().contains(&needle)
                            && !entry.title.to_lowercase().contains(&needle)
                            && !entry.folder.to_lowercase().contains(&needle)
                        {
                            continue;
                        }
                        shown += 1;
                        let is_selected = selected.as_deref() == Some(entry.id.as_str());
                        let response = ui.selectable_label(is_selected, &entry.display);
                        if response.clicked() {
                            clicked = Some(entry.id.clone());
                        }
                    }
                    if shown == 0 {
                        ui.weak("Подходящих аккаунтов нет.");
                    }
                });
            if let Some(id) = clicked {
                *selected = Some(id);
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Отмена").clicked() {
                    cancel = true;
                }
                let can_pick = selected
                    .as_deref()
                    .is_some_and(|id| entries.iter().any(|entry| entry.id.as_str() == id));
                if ui
                    .add_enabled(can_pick, egui::Button::new("Выбрать"))
                    .clicked()
                {
                    picked = (*selected).clone();
                    cancel = true;
                }
            });
        });
        let closed = cancel || modal.should_close();
        if closed {
            self.open = false;
        }
        (closed, if closed { picked } else { None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;
    use eframe::egui::{vec2, Event, PointerButton, Pos2, Rect};
    use serde_json::json;

    #[test]
    fn plans_panel_reads_live_report_blockers_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let plans_path = dir.path().join("google_warmup_plans.json");
        let journal_path = dir.path().join("native-runs.sqlite3");

        let account_a = "0123456789abcdef0123456789abcdef";
        let account_b = "fedcba9876543210fedcba9876543210";
        let account_c = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let today = Local::now().date_naive();
        let today_str = today.format("%Y-%m-%d").to_string();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let yesterday_ms = (chrono::Utc::now() - ChronoDuration::days(2)).timestamp_millis();

        let plans = json!({
            account_a: {
                "account_entry_id": account_a,
                "region": "US",
                "device_id": "USB1",
                "target_days": 5,
                "auth_route": "android_settings",
                "strict_env": true,
                "tg_notify": false,
                "auto_continue": true,
                "paused": false,
                "pause_after": false,
                "daily_time": "",
                "next_session_at": "2026-12-19T10:00:00Z",
                "completed_days": 2,
                "last_session_date": "2026-12-17",
                "last_session_at": "2026-12-17T10:00:00Z",
                "status": "active",
                "history": [{
                    "day": 1,
                    "date": "2026-12-16",
                    "phase": "day1_init",
                    "at": "2026-12-16T10:00:00Z"
                }]
            },
            account_b: {
                "account_entry_id": account_b,
                "region": "CA",
                "device_id": "USB2",
                "target_days": 7,
                "auto_continue": true,
                "paused": false,
                "completed_days": 0,
                "last_session_date": "2026-12-15",
                "status": "active",
                "history": []
            },
            account_c: {
                "account_entry_id": account_c,
                "region": "DE",
                "device_id": "USB3",
                "target_days": 4,
                "auto_continue": true,
                "paused": false,
                "completed_days": 1,
                "last_session_date": today_str,
                "status": "active",
                "history": []
            }
        });
        std::fs::write(&plans_path, serde_json::to_vec_pretty(&plans).unwrap()).unwrap();

        {
            let _schema = droidhub_core::journal::Journal::open(&journal_path).unwrap();
        }
        {
            let db = Connection::open(&journal_path).unwrap();
            let insert_run = |run_id: &str,
                              account: &str,
                              device: &str,
                              run_status: &str,
                              created: i64,
                              target_status: &str,
                              result: Option<&str>| {
                let params = json!({"account_entry_id": account, "region": "US"}).to_string();
                db.execute(
                    "INSERT INTO runs(run_id,scenario,request_id,params,status,created_at)
                     VALUES(?1,'google_warmup',?2,?3,?4,?5)",
                    rusqlite::params![
                        run_id,
                        format!("{run_id}-request"),
                        params,
                        run_status,
                        created
                    ],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO run_targets(run_id,device_id,ord,status,result)
                     VALUES(?1,?2,0,?3,?4)",
                    rusqlite::params![run_id, device, target_status, result],
                )
                .unwrap();
            };
            insert_run(
                "rust-100-1",
                account_a,
                "USB1",
                "running",
                now_ms,
                "running",
                None,
            );
            insert_run(
                "rust-050-0",
                account_a,
                "USB1",
                "failed",
                yesterday_ms,
                "failed",
                Some(r#"{"status":"failed","code":"WARMUP_CAPTCHA"}"#),
            );
            insert_run(
                "rust-200-2",
                account_b,
                "USB2",
                "failed",
                now_ms,
                "failed",
                Some(r#"{"status":"failed","code":"WARMUP_CAPTCHA"}"#),
            );
            insert_run(
                "rust-300-3",
                account_c,
                "USB3",
                "failed",
                now_ms,
                "failed",
                Some(r#"{"status":"failed","code":"WARMUP_DAY_COOLDOWN"}"#),
            );
            db.close().map_err(|(_, error)| error).unwrap();
        }

        let store = PlanStore::new(&plans_path);
        let due = store.unfinished().unwrap();
        let statuses = read_statuses(&journal_path, &due).unwrap();
        let by_id = |id: &str| {
            due.iter()
                .zip(statuses.iter())
                .find(|(p, _)| p.account_entry_id == id)
                .unwrap()
                .1
        };
        assert!(by_id(account_a).is_live());
        assert_eq!(by_id(account_a).report_run(), Some("rust-100-1"));
        assert!(by_id(account_b).failed_today(today));
        assert!(!by_id(account_c).failed_today(today));

        // Corrupt journal must fail closed.
        let bad_journal = dir.path().join("bad.sqlite3");
        std::fs::write(&bad_journal, b"not sqlite").unwrap();
        assert!(read_statuses(&bad_journal, &due).is_err());

        // Missing journal succeeds with empty statuses.
        assert_eq!(
            read_statuses(&dir.path().join("missing.sqlite3"), &due)
                .unwrap()
                .len(),
            3
        );

        let mut panel = WarmupPlansPanel::new(plans_path.clone(), journal_path.clone());
        let mut blockers = BTreeMap::new();
        blockers.insert(account_c.to_owned(), "Проверьте кабель USB".to_owned());
        panel.set_auto_blockers(blockers);
        panel.refresh();
        assert!(panel.has_content());
        assert!(panel.includes_run("rust-100-1"));
        assert!(!panel.includes_run("rust-050-0"));

        let devices = vec![json!({"serial":"USB1","model":"Pixel 8","status":"ready"})];
        let ctx = egui::Context::default();
        let render = |panel: &mut WarmupPlansPanel, events: Vec<Event>| -> Vec<(String, Pos2)> {
            let mut action = None;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(980., 620.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.set_width(920.);
                        action = panel.show(ui, true, false, &devices, |device| {
                            format!("Телефон {device}")
                        });
                    });
                },
            );
            assert!(action.is_none());
            output
                .shapes
                .into_iter()
                .filter_map(|shape| match shape.shape {
                    egui::Shape::Text(text) => Some((text.galley.text().to_owned(), text.pos)),
                    _ => None,
                })
                .collect()
        };

        let texts = render(&mut panel, vec![]);
        let all_text = texts
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all_text.contains("Планы прогрева"));
        assert!(all_text.contains("Проверьте кабель USB"));
        assert!(all_text.contains("Телефон USB1"));
        assert!(!all_text.contains(account_a));
        assert!(!all_text.contains(account_b));
        assert!(!all_text.contains(account_c));

        panel.select_account(account_a.to_owned());
        let texts = render(&mut panel, vec![]);
        assert!(texts.iter().any(|(t, _)| t == "Пауза после сеанса"));
        assert!(texts.iter().any(|(t, _)| t == "Остановить сеанс…"));
        assert!(texts.iter().any(|(t, _)| t == "Открыть текущий сеанс"));

        // Pause after session and stale snapshot rejection.
        let plan_a = store
            .unfinished()
            .unwrap()
            .into_iter()
            .find(|p| p.account_entry_id == account_a)
            .unwrap();
        store
            .apply_change(
                &plan_a,
                PlanChange::Pause {
                    paused: true,
                    after_session: true,
                },
            )
            .unwrap();
        assert!(store.apply_change(&plan_a, PlanChange::End).is_err());

        panel.confirm = Some(PlanConfirm::End {
            expected: plan_a,
            device: "Телефон USB1".to_owned(),
        });
        panel.leave();
        assert!(panel.confirm.is_none());

        // Missing/broken plans file surfaces load_error and keeps has_content() true.
        std::fs::write(&plans_path, b"not json").unwrap();
        panel.refresh();
        assert!(panel.load_error.is_some());
        assert!(panel.has_content());

        let _ = PointerButton::Primary;
    }

    #[test]
    fn vault_account_picker_hides_ids_and_emails_and_disambiguates() {
        use droidhub_core::vault::DemoVault;

        let mut demo = DemoVault::default();
        let proxy_id = demo
            .save(&json!({
                "folder": "proxy",
                "title": "Прокси дом",
                "proxy_url": "http://proxy.example.test:8080"
            }))
            .unwrap();
        let youtube_id = demo
            .save(&json!({
                "folder": "youtube",
                "title": "Канал",
                "login": "viewer@example.test"
            }))
            .unwrap();
        let google_1 = demo
            .save(&json!({
                "folder": "google",
                "title": "Рабочий",
                "login": "one@example.test"
            }))
            .unwrap();
        let google_2 = demo
            .save(&json!({
                "folder": "google",
                "title": "Рабочий",
                "login": "two@example.test"
            }))
            .unwrap();
        let google_email = demo
            .save(&json!({
                "folder": "google",
                "title": "secret@example.test",
                "login": "secret@example.test"
            }))
            .unwrap();

        let mut picker = VaultAccountPicker::open_demo(&demo);
        assert_eq!(picker.entries.len(), 4);
        assert!(picker.entries.iter().all(|e| e.id != proxy_id));
        let l1 = picker.label_for(&google_1).unwrap();
        let l2 = picker.label_for(&google_2).unwrap();
        assert_ne!(l1, l2);
        assert!(l1.contains("Рабочий") && l2.contains("Рабочий"));
        assert!(!picker.label_for(&google_email).unwrap().contains('@'));
        assert!(!picker
            .label_for(&youtube_id)
            .unwrap()
            .contains(&youtube_id[..8]));

        picker.query = "канал".to_owned();
        assert_eq!(picker.filtered().len(), 1);
        picker.query.clear();

        let ctx = egui::Context::default();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900., 600.))),
                ..Default::default()
            },
            |ctx| {
                let _ = picker.show(ctx);
            },
        );
        let out = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900., 600.))),
                ..Default::default()
            },
            |ctx| {
                let _ = picker.show(ctx);
            },
        );
        let texts: Vec<String> = out
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t == "Выбор аккаунта"));
        assert!(!texts.iter().any(|t| t.contains('@')));
        assert!(!texts.iter().any(|t| t.contains("ID:")));
        assert!(!texts.iter().any(|t| t.contains(&proxy_id[..8])));
    }
}
