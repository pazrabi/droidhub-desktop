//! Интерфейс многодневных планов прогрева Google и выбора аккаунта из Хранилища.

use super::chrome;
use chrono::{DateTime, Local, NaiveDate};
use droidhub_core::google_warmup_store::{PlanRecord, PlanStore};
use eframe::egui::{self, vec2, Align2, Color32, FontId, Rect, RichText};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const STATE_RUNNING: &str = "Выполняется";
const STATE_QUEUED: &str = "В очереди";
const STATE_ATTENTION: &str = "Требует внимания";
const STATE_PAUSED: &str = "План на паузе";
const STATE_COOLDOWN: &str = "Пауза до следующего дня";
const STATE_WAITING: &str = "Ожидает запуска";

const ROW_HEIGHT: f32 = 28.;
const HEAD_HEIGHT: f32 = 24.;
const HEADINGS: [&str; 7] = [
    "Телефон",
    "Регион",
    "Прогресс",
    "Состояние",
    "Последний сеанс",
    "Следующий сеанс",
    "Календарь",
];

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
    OpenRun(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct FinishedRun {
    run_id: String,
    status: String,
    code: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RunStatus {
    live: Option<String>,
    finished: Option<FinishedRun>,
}

impl RunStatus {
    fn needs_attention(&self) -> bool {
        self.finished.as_ref().is_some_and(|run| {
            matches!(run.status.as_str(), "failed" | "partial")
                && run.code.as_deref() != Some("WARMUP_DAY_COOLDOWN")
        })
    }

    fn report_run(&self) -> Option<&str> {
        self.finished.as_ref().map(|run| run.run_id.as_str())
    }
}

fn journal_status(path: &Path, account_entry_id: &str, device_id: &str) -> RunStatus {
    let mut status = RunStatus::default();
    if !path.is_file() {
        return status;
    }
    let Ok(db) = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return status;
    };
    let _ = db.busy_timeout(Duration::from_millis(200));

    status.live = db
        .query_row(
            "SELECT r.status FROM runs r JOIN run_targets t ON t.run_id = r.run_id
             WHERE r.scenario = 'google_warmup'
               AND r.status IN ('queued', 'running')
               AND json_valid(r.params)
               AND json_extract(r.params, '$.account_entry_id') = ?1
               AND t.device_id = ?2
             ORDER BY (r.status = 'running') DESC, r.created_at DESC
             LIMIT 1",
            rusqlite::params![account_entry_id, device_id],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();

    let finished: Option<(String, String, Option<String>)> = db
        .query_row(
            "SELECT r.run_id, t.status,
                    CASE WHEN json_valid(t.result)
                              AND json_type(t.result, '$.code') = 'text'
                         THEN json_extract(t.result, '$.code') END
             FROM runs r JOIN run_targets t ON t.run_id = r.run_id
             WHERE r.scenario = 'google_warmup'
               AND r.status NOT IN ('queued', 'running')
               AND json_valid(r.params)
               AND json_extract(r.params, '$.account_entry_id') = ?1
               AND t.device_id = ?2
             ORDER BY r.created_at DESC, r.run_id DESC
             LIMIT 1",
            rusqlite::params![account_entry_id, device_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, Option<String>>(2)?)),
        )
        .optional()
        .ok()
        .flatten();
    if let Some((run_id, run_status, result_code)) = finished {
        let code = result_code.or_else(|| event_code(&db, &run_id, device_id));
        status.finished = Some(FinishedRun {
            run_id,
            status: run_status,
            code,
        });
    }
    status
}

fn event_code(db: &Connection, run_id: &str, device_id: &str) -> Option<String> {
    db.query_row(
        "SELECT code FROM run_events
         WHERE run_id = ?1 AND device_id = ?2 AND code IS NOT NULL
         ORDER BY cursor DESC LIMIT 1",
        rusqlite::params![run_id, device_id],
        |row| row.get(0),
    )
    .optional()
    .ok()
    .flatten()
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
        .unwrap_or_else(|| "—".to_owned())
}

fn is_paused(plan: &PlanRecord) -> bool {
    plan.paused || plan.status == "paused"
}

fn next_session_text(plan: &PlanRecord) -> String {
    if is_paused(plan) || !plan.auto_continue {
        return "—".to_owned();
    }
    format_timestamp(&plan.next_session_at).unwrap_or_else(|| "—".to_owned())
}

fn state_label(plan: &PlanRecord, status: &RunStatus, today: &str) -> &'static str {
    if let Some(live) = &status.live {
        return if live == "running" {
            STATE_RUNNING
        } else {
            STATE_QUEUED
        };
    }
    if is_paused(plan) {
        return STATE_PAUSED;
    }
    if status.needs_attention() {
        return STATE_ATTENTION;
    }
    if !today.is_empty() && plan.last_session_date == today {
        return STATE_COOLDOWN;
    }
    STATE_WAITING
}

fn state_color(state: &str) -> Color32 {
    match state {
        STATE_RUNNING => crate::chrome::colors().accent,
        STATE_ATTENTION => crate::chrome::colors().warning,
        _ => crate::chrome::colors().muted,
    }
}

fn column_widths(width: f32) -> [f32; 7] {
    let calendar = 126.0_f32.min((width * 0.22).max(96.));
    let rest = (width - calendar).max(0.);
    let weights = [16., 10., 16., 20., 14., 14.];
    let total: f32 = weights.iter().sum();
    let mut widths = [0.; 7];
    for (slot, weight) in widths.iter_mut().zip(weights) {
        *slot = rest * weight / total;
    }
    widths[6] = calendar;
    widths
}

struct PlanRow {
    plan: PlanRecord,
    status: RunStatus,
}

pub(super) struct WarmupPlansPanel {
    plans_path: PathBuf,
    journal_path: PathBuf,
    rows: Vec<PlanRow>,
    selected: Option<String>,
    error: Option<String>,
    load_error: Option<String>,
    confirm_cancel: Option<(String, u32, u32)>,
    auto_blockers: BTreeMap<String, String>,
    next_refresh: Option<Instant>,
}

impl Default for WarmupPlansPanel {
    fn default() -> Self {
        Self::new(PlanStore::default_path(), super::runner::path())
    }
}

impl WarmupPlansPanel {
    pub fn new(plans_path: PathBuf, journal_path: PathBuf) -> Self {
        Self {
            plans_path,
            journal_path,
            rows: Vec::new(),
            selected: None,
            error: None,
            load_error: None,
            confirm_cancel: None,
            auto_blockers: BTreeMap::new(),
            next_refresh: None,
        }
    }

    pub fn refresh(&mut self) {
        match PlanStore::new(&self.plans_path).unfinished() {
            Ok(plans) => {
                self.load_error = None;
                let journal = &self.journal_path;
                let mut rows: Vec<PlanRow> = plans
                    .into_iter()
                    .map(|plan| {
                        let status =
                            journal_status(journal, &plan.account_entry_id, &plan.device_id);
                        PlanRow { plan, status }
                    })
                    .collect();
                rows.sort_by(|a, b| {
                    a.plan
                        .device_id
                        .cmp(&b.plan.device_id)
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
                    }
                }
            }
            Err(message) => {
                self.rows.clear();
                self.selected = None;
                self.load_error = Some(message);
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

    pub fn set_auto_blockers(&mut self, blockers: BTreeMap<String, String>) {
        self.auto_blockers = blockers;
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
        alias: impl Fn(&str) -> String,
    ) -> Option<PlanAction> {
        if allowed {
            self.poll(ui.ctx());
        }
        let mut action = None;
        chrome::surface().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Многодневные планы прогрева Google").font(chrome::bold(ui, 17.)),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(allowed, egui::Button::new("Обновить планы"))
                        .clicked()
                    {
                        self.refresh();
                    }
                });
            });
            if !allowed {
                ui.weak("Управление планами доступно в режиме USB.");
                return;
            }
            if let Some(error) = self.error.as_deref().or(self.load_error.as_deref()) {
                ui.colored_label(crate::chrome::colors().error, error);
            }
            if self.rows.is_empty() {
                if self.error.is_none() && self.load_error.is_none() {
                    ui.weak("Активных многодневных планов Google нет.");
                }
                return;
            }
            let today = Local::now().date_naive().format("%Y-%m-%d").to_string();
            self.table(ui, &alias, &today);
            action = self.details(ui, busy, &alias);
        });

        if self.confirm_cancel.is_some() {
            let (account, completed, target) = self.confirm_cancel.clone().unwrap();
            let mut decision = None;
            let modal = crate::chrome::modal("warmup-plan-cancel").show(ui.ctx(), |ui| {
                ui.set_width(380.);
                ui.label(RichText::new("Завершение плана").font(chrome::bold(ui, 17.)));
                ui.add_space(6.);
                ui.label(format!(
                    "Завершить многодневный прогрев ({completed} из {target} дн.)?"
                ));
                ui.add_space(10.);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(chrome::destructive("Завершить")).clicked() {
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
                    self.confirm_cancel = None;
                    let result = PlanStore::new(&self.plans_path).cancel_plan(&account);
                    match result {
                        Ok(_) => {
                            self.selected = None;
                            self.refresh();
                        }
                        Err(error) => self.set_error(error),
                    }
                }
                Some(false) => self.confirm_cancel = None,
                None => {}
            }
        }
        action
    }

    fn table(&mut self, ui: &mut egui::Ui, alias: &impl Fn(&str) -> String, today: &str) {
        let width = ui.available_width();
        let widths = column_widths(width);
        let (header, _) =
            ui.allocate_exact_size(vec2(width, HEAD_HEIGHT + 4.), egui::Sense::hover());
        ui.painter()
            .rect_filled(header, 6., crate::chrome::colors().control);
        ui.painter().hline(
            header.x_range(),
            header.bottom(),
            egui::Stroke::new(1_f32, crate::chrome::colors().line),
        );
        let mut x = header.left();
        for (i, title) in HEADINGS.iter().enumerate() {
            let cell = Rect::from_min_size(
                egui::pos2(x, header.top()),
                vec2(widths[i], header.height()),
            );
            x += widths[i];
            ui.painter()
                .with_clip_rect(cell.intersect(ui.clip_rect()))
                .text(
                    cell.left_center() + vec2(8., 0.),
                    Align2::LEFT_CENTER,
                    *title,
                    chrome::bold(ui, 12.5),
                    crate::chrome::colors().muted,
                );
        }

        let mut clicked: Option<String> = None;
        for row in &self.rows {
            let plan = &row.plan;
            let state = state_label(plan, &row.status, today);
            let name = {
                let alias = alias(&plan.device_id);
                if alias.trim().is_empty() {
                    plan.device_id.clone()
                } else {
                    alias
                }
            };
            let progress = format!("{} из {} дней", plan.completed_days, plan.target_days);
            let last = last_session_text(plan);
            let next = next_session_text(plan);
            let is_selected = self.selected.as_deref() == Some(plan.account_entry_id.as_str());
            let (rect, response) =
                ui.allocate_exact_size(vec2(width, ROW_HEIGHT + 4.), egui::Sense::click());
            if is_selected {
                ui.painter()
                    .rect_filled(rect, 6., ui.visuals().selection.bg_fill);
                let bar = Rect::from_min_size(
                    egui::pos2(rect.left() + 2., rect.center().y - 8.),
                    vec2(2.5, 16.),
                );
                ui.painter()
                    .rect_filled(bar, 1.5, crate::chrome::colors().primary);
            } else if response.hovered() {
                ui.painter()
                    .rect_filled(rect, 6., crate::chrome::colors().hover);
            }
            ui.painter().hline(
                rect.x_range(),
                rect.bottom(),
                egui::Stroke::new(1_f32, crate::chrome::colors().line.gamma_multiply(0.55)),
            );
            if response.clicked() {
                clicked = Some(plan.account_entry_id.clone());
            }

            let labels = [&name, &plan.region, &progress, state, &last, &next];
            let mut x = rect.left();
            for (i, label) in labels.iter().enumerate() {
                let cell =
                    Rect::from_min_size(egui::pos2(x, rect.top()), vec2(widths[i], rect.height()));
                x += widths[i];
                let color = if i == 3 {
                    state_color(state)
                } else if matches!(i, 4 | 5) {
                    crate::chrome::colors().muted
                } else {
                    ui.visuals().text_color()
                };
                let font = if matches!(i, 2 | 4 | 5) {
                    FontId::monospace(12.5)
                } else {
                    FontId::proportional(13.5)
                };
                ui.painter()
                    .with_clip_rect(cell.intersect(ui.clip_rect()))
                    .text(
                        cell.left_center() + vec2(8., 0.),
                        Align2::LEFT_CENTER,
                        *label,
                        font,
                        color,
                    );
            }

            let calendar =
                Rect::from_min_size(egui::pos2(x, rect.top()), vec2(widths[6], rect.height()));
            if plan.history.is_empty() {
                ui.painter()
                    .with_clip_rect(calendar.intersect(ui.clip_rect()))
                    .text(
                        calendar.left_center() + vec2(6., 0.),
                        Align2::LEFT_CENTER,
                        "—",
                        FontId::proportional(14.),
                        crate::chrome::colors().muted,
                    );
            } else {
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(calendar.shrink2(vec2(3., 2.)))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                child.set_clip_rect(calendar.intersect(ui.clip_rect()));
                child.menu_button(format!("Сеансы ({})", plan.history.len()), |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt(("warmup-history", &plan.account_entry_id))
                        .max_height(240.)
                        .show(ui, |ui| {
                            for entry in plan.history.iter().rev().take(60) {
                                let date =
                                    format_date(&entry.date).unwrap_or_else(|| entry.date.clone());
                                ui.label(format!("День {} · {date}", entry.day));
                            }
                        });
                });
            }
        }
        if clicked.is_some() {
            self.selected = clicked;
        }
    }

    fn details(
        &mut self,
        ui: &mut egui::Ui,
        busy: bool,
        alias: &impl Fn(&str) -> String,
    ) -> Option<PlanAction> {
        let Some(row) = self
            .selected
            .as_deref()
            .and_then(|id| self.rows.iter().find(|row| row.plan.account_entry_id == id))
        else {
            ui.weak("Выберите план в таблице.");
            return None;
        };
        let plan = row.plan.clone();
        let status = row.status.clone();
        let blocker = self.auto_blockers.get(&plan.device_id).cloned();
        let device = {
            let alias = alias(&plan.device_id);
            if alias.trim().is_empty() {
                plan.device_id.clone()
            } else {
                alias
            }
        };

        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(device).font(chrome::bold(ui, 16.)));
            ui.label(format!(
                "{} из {} дней",
                plan.completed_days, plan.target_days
            ));
            if !plan.region.trim().is_empty() {
                ui.label(format!("Регион: {}", plan.region));
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("Последний сеанс: {}", last_session_text(&plan)));
            ui.weak(if is_paused(&plan) {
                STATE_PAUSED
            } else if !plan.auto_continue {
                "Только вручную"
            } else {
                "Автопродолжение включено"
            });
        });
        if let Some(reason) = blocker {
            if !reason.trim().is_empty() {
                ui.colored_label(
                    crate::chrome::colors().warning,
                    format!("Автозапуск заблокирован: {reason}"),
                );
            }
        }

        let mut action = None;
        let paused = is_paused(&plan);
        let live = status.live.is_some();
        let run_id = status.report_run().map(str::to_owned);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!busy && !live, egui::Button::new("Запустить день"))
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
            if ui
                .button(if paused {
                    "Возобновить"
                } else {
                    "Пауза"
                })
                .clicked()
            {
                let result =
                    PlanStore::new(&self.plans_path).set_paused(&plan.account_entry_id, !paused);
                match result {
                    Ok(_) => self.refresh(),
                    Err(error) => self.set_error(error),
                }
            }
            if ui.button("Завершить план").clicked() {
                self.confirm_cancel = Some((
                    plan.account_entry_id.clone(),
                    plan.completed_days,
                    plan.target_days,
                ));
            }
            if ui
                .add_enabled(run_id.is_some(), egui::Button::new("Открыть отчёт"))
                .clicked()
            {
                if let Some(run_id) = run_id.clone() {
                    action = Some(PlanAction::OpenRun(run_id));
                }
            }
        });
        action
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AccountEntry {
    id: String,
    title: String,
    folder: String,
}

fn account_entries(value: &serde_json::Value) -> Vec<AccountEntry> {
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
            Some(AccountEntry { id, title, folder })
        })
        .collect::<Vec<_>>();
    entries.sort_by(|a, b| {
        (a.folder != "Google")
            .cmp(&(b.folder != "Google"))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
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
    fn from_result(result: Result<serde_json::Value, String>) -> Self {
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
                    || entry.title.to_lowercase().contains(&query)
                    || entry.folder.to_lowercase().contains(&query)
            })
            .collect()
    }

    pub fn label_for(&self, id: &str) -> Option<String> {
        self.entries
            .iter()
            .find(|e| e.id == id)
            .map(|e| format!("{} · {}", e.folder, e.title))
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
        let modal = crate::chrome::modal("vault-account-picker").show(ctx, |ui| {
            ui.set_width(460.);
            ui.label(RichText::new("Выбор аккаунта из Хранилища").font(chrome::bold(ui, 17.5)));
            ui.add_space(6.);
            if let Some(message) = error {
                ui.colored_label(crate::chrome::colors().error, message);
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
                            && !entry.title.to_lowercase().contains(&needle)
                            && !entry.folder.to_lowercase().contains(&needle)
                        {
                            continue;
                        }
                        shown += 1;
                        let is_selected = selected.as_deref() == Some(entry.id.as_str());
                        let prefix: String = entry.id.chars().take(8).collect();
                        let response = ui
                            .selectable_label(
                                is_selected,
                                format!("[{}] {}", entry.folder, entry.title),
                            )
                            .on_hover_text(format!("ID: {prefix}…"));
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
    use eframe::egui::{Event, PointerButton, Pos2};
    use serde_json::json;

    #[test]
    fn plans_panel_reads_unfinished_pauses_resumes_and_cancels() {
        let dir = tempfile::tempdir().unwrap();
        let plans_path = dir.path().join("google_warmup_plans.json");
        let journal_path = dir.path().join("native-runs.sqlite3");

        let account_a = "0123456789abcdef0123456789abcdef";
        let account_b = "fedcba9876543210fedcba9876543210";
        let account_c = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let today = Local::now().date_naive().format("%Y-%m-%d").to_string();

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
                "last_session_date": today,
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
                300,
                "running",
                None,
            );
            insert_run(
                "rust-050-0",
                account_a,
                "USB1",
                "failed",
                50,
                "failed",
                Some(r#"{"status":"failed","code":"WARMUP_CAPTCHA"}"#),
            );
            insert_run(
                "rust-200-2",
                account_b,
                "USB2",
                "failed",
                200,
                "failed",
                Some(r#"{"status":"failed","code":"WARMUP_CAPTCHA"}"#),
            );
            insert_run(
                "rust-300-3",
                account_c,
                "USB3",
                "failed",
                100,
                "failed",
                Some(r#"{"status":"failed","code":"WARMUP_DAY_COOLDOWN"}"#),
            );
            db.close().map_err(|(_, error)| error).unwrap();
        }

        let store = PlanStore::new(&plans_path);
        let mut panel = WarmupPlansPanel::new(plans_path.clone(), journal_path.clone());
        panel.refresh();
        assert!(panel.error.is_none() && panel.load_error.is_none());
        assert_eq!(panel.rows.len(), 3);

        fn row<'a>(panel: &'a WarmupPlansPanel, account: &str) -> &'a PlanRow {
            panel
                .rows
                .iter()
                .find(|row| row.plan.account_entry_id == account)
                .unwrap()
        }
        let state = |panel: &WarmupPlansPanel, account: &str| {
            let row = row(panel, account);
            state_label(&row.plan, &row.status, &today).to_owned()
        };

        assert_eq!(
            row(&panel, account_a).status.live.as_deref(),
            Some("running")
        );
        assert_eq!(
            row(&panel, account_a).status.report_run(),
            Some("rust-050-0")
        );
        assert_eq!(state(&panel, account_a), STATE_RUNNING);
        assert_eq!(
            row(&panel, account_b).status.report_run(),
            Some("rust-200-2")
        );
        assert_eq!(state(&panel, account_b), STATE_ATTENTION);
        assert_eq!(state(&panel, account_c), STATE_COOLDOWN);

        panel.set_error("Сбой чтения");
        assert_eq!(panel.error.as_deref(), Some("Сбой чтения"));
        panel.set_error("");
        assert!(panel.error.is_none());

        let mut blockers = BTreeMap::new();
        blockers.insert("USB1".to_owned(), "Телефон не готов".to_owned());
        panel.set_auto_blockers(blockers);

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
                        action = panel.show(ui, true, false, |device| format!("Телефон {device}"));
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
        let has =
            |texts: &[(String, Pos2)], needle: &str| texts.iter().any(|(text, _)| text == needle);
        assert!(has(&texts, "Многодневные планы прогрева Google"));
        assert!(has(&texts, "Телефон USB1"));
        assert!(has(&texts, "Выполняется"));
        assert!(has(&texts, "Требует внимания"));
        assert!(has(&texts, "2 из 5 дней"));
        assert!(has(&texts, "Сеансы (1)"));
        assert!(!has(&texts, "День 1 · 16.12.2026"));
        let all_text = texts
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!all_text.contains(account_a));
        assert!(!all_text.contains(account_b));
        assert!(!all_text.contains(account_c));

        let row_pos = texts
            .iter()
            .find(|(text, _)| text == "Телефон USB1")
            .map(|(_, pos)| *pos + vec2(3., 3.))
            .unwrap();
        for pressed in [true, false] {
            render(
                &mut panel,
                vec![
                    Event::PointerMoved(row_pos),
                    Event::PointerButton {
                        pos: row_pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
        assert_eq!(panel.selected.as_deref(), Some(account_a));

        let texts = render(&mut panel, vec![]);
        assert!(has(&texts, "Запустить день"));
        assert!(has(&texts, "Пауза"));
        assert!(has(&texts, "Завершить план"));
        assert!(has(&texts, "Открыть отчёт"));
        assert!(has(&texts, "Автозапуск заблокирован: Телефон не готов"));
        assert!(texts
            .iter()
            .any(|(text, _)| text.starts_with("Последний сеанс: 17.12.2026")));

        store.set_paused(account_b, true).unwrap();
        panel.refresh();
        assert_eq!(state(&panel, account_b), STATE_PAUSED);
        store.set_paused(account_b, false).unwrap();
        panel.refresh();
        assert_eq!(state(&panel, account_b), STATE_ATTENTION);

        panel.selected = Some(account_b.to_owned());
        store.cancel_plan(account_a).unwrap();
        panel.refresh();
        assert_eq!(panel.rows.len(), 2);
        assert!(panel
            .rows
            .iter()
            .all(|row| row.plan.account_entry_id != account_a));

        std::fs::write(&plans_path, b"not json").unwrap();
        panel.refresh();
        assert!(panel.load_error.is_some());
        assert!(panel.rows.is_empty());

        let mut denied_action = None;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(980., 620.))),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    denied_action = panel.show(ui, false, false, |device| device.to_owned());
                });
            },
        );
        assert!(denied_action.is_none());
        let denied: Vec<String> = output
            .shapes
            .into_iter()
            .filter_map(|shape| match shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(denied
            .iter()
            .any(|text| text == "Управление планами доступно в режиме USB."));
    }

    #[test]
    fn vault_account_picker_filters_proxies_and_selects_account() {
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
        let google_id = demo
            .save(&json!({
                "folder": "google",
                "title": "Почта",
                "login": "owner@example.test"
            }))
            .unwrap();
        for id in [&proxy_id, &youtube_id, &google_id] {
            assert_eq!(id.len(), 32);
            assert!(id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
        }

        let mut picker = VaultAccountPicker::open_demo(&demo);
        assert_eq!(picker.entries.len(), 2);
        assert_eq!(picker.entries[0].id, google_id);
        assert_eq!(picker.entries[0].folder, "Google");
        assert_eq!(picker.entries[1].id, youtube_id);
        assert!(picker.entries.iter().all(|entry| entry.id != proxy_id));
        assert_eq!(
            picker
                .entries
                .iter()
                .map(|entry| format!("[{}] {}", entry.folder, entry.title))
                .collect::<Vec<_>>(),
            vec!["[Google] Почта".to_owned(), "[YouTube] Канал".to_owned()]
        );

        picker.query = "канал".to_owned();
        let filtered = picker.filtered();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, youtube_id);
        picker.query = "GOO".to_owned();
        assert_eq!(picker.filtered().len(), 1);
        picker.query = "прокси".to_owned();
        assert!(picker.filtered().is_empty());
        picker.query.clear();
        assert_eq!(picker.filtered().len(), 2);

        let ctx = egui::Context::default();
        let frame = |picker: &mut VaultAccountPicker,
                     events: Vec<Event>|
         -> (Vec<(String, Pos2)>, (bool, Option<String>)) {
            let mut result = (false, None);
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900., 600.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    result = picker.show(ctx);
                },
            );
            let texts = output
                .shapes
                .into_iter()
                .filter_map(|shape| match shape.shape {
                    egui::Shape::Text(text) => Some((text.galley.text().to_owned(), text.pos)),
                    _ => None,
                })
                .collect();
            (texts, result)
        };
        let click = |pos: Pos2| {
            [
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                ],
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: Default::default(),
                    },
                ],
            ]
        };

        let (_, first) = frame(&mut picker, vec![]);
        assert_eq!(first, (false, None));
        let (texts, result) = frame(&mut picker, vec![]);
        assert_eq!(result, (false, None));
        assert!(texts
            .iter()
            .any(|(text, _)| text == "Выбор аккаунта из Хранилища"));
        assert!(texts.iter().any(|(text, _)| text == "[Google] Почта"));
        assert!(texts.iter().any(|(text, _)| text == "[YouTube] Канал"));
        assert!(!texts.iter().any(|(text, _)| text.contains("Прокси дом")));
        assert!(!texts.iter().any(|(text, _)| text.contains(&proxy_id[..8])));

        let row_pos = texts
            .iter()
            .find(|(text, _)| text == "[Google] Почта")
            .map(|(_, pos)| *pos + vec2(3., 3.))
            .unwrap();
        for events in click(row_pos) {
            frame(&mut picker, events);
        }
        assert_eq!(picker.selected.as_deref(), Some(google_id.as_str()));

        let (texts, _) = frame(&mut picker, vec![]);
        let pick_pos = texts
            .iter()
            .find(|(text, _)| text == "Выбрать")
            .map(|(_, pos)| *pos + vec2(6., 6.))
            .unwrap();
        let mut last = (false, None);
        for events in click(pick_pos) {
            last = frame(&mut picker, events).1;
        }
        assert_eq!(last, (true, Some(google_id.clone())));
        assert!(!picker.open);

        let dir = tempfile::tempdir().unwrap();
        let disk = VaultAccountPicker::open_disk(&dir.path().join("vault.dhv"));
        assert!(disk.open && disk.query.is_empty());

        let mut reopened = VaultAccountPicker::open_demo(&demo);
        let (_, first) = frame(&mut reopened, vec![]);
        assert_eq!(first, (false, None));
        let _ = frame(&mut reopened, vec![]);
        let (_, closed) = frame(
            &mut reopened,
            vec![Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        assert_eq!(closed, (true, None));
        assert!(!reopened.open);
    }
}
