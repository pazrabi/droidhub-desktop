use droidhub_core::paths::home_dir;
pub(super) use droidhub_core::paths::storage_dir;
use eframe::egui::{self, Color32, RichText};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension};
use std::{collections::HashMap, path::PathBuf, time::Duration};

const SCHEMA_VERSION: &str = "1";
const RECENT_LIMIT: i64 = 100;
const EVENTS_LIMIT: i64 = 100;
const SQLITE_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Default, Debug, Clone)]
struct RunSummary {
    run_id: String,
    scenario: String,
    status: String,
    created_at: i64,
    parent_run_id: Option<String>,
    target_count: u32,
    devices: Vec<String>,
}

#[derive(Default, Debug, Clone)]
struct TargetInfo {
    title: String,
    device_id: String,
    status: String,
    code: Option<String>,
    step: Option<String>,
    last_ok_step: Option<String>,
    safe_retry: Option<bool>,
    retry_allowed: bool,
    battery: Option<u8>,
    steps: Option<Vec<serde_json::Value>>,
    missing_result: bool,
    progress: Option<(String, String)>,
}

#[derive(Default, Debug, Clone)]
struct EventInfo {
    cursor: i64,
    device_id: String,
    step_id: Option<String>,
    status: String,
    code: Option<String>,
    created_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventPage {
    Latest,
    Older(i64),
    Newer(i64),
}

#[derive(Debug)]
struct LoadedDetail {
    path: String,
    run_id: String,
    outcome: Result<RunDetail, String>,
}

#[derive(Default, Debug, Clone)]
struct RunDetail {
    simulated: bool,
    run_id: String,
    scenario: String,
    status: String,
    created_at: i64,
    parent_run_id: Option<String>,
    targets: Vec<TargetInfo>,
    events: Vec<EventInfo>,
    events_first_cursor: Option<i64>,
    events_last_cursor: Option<i64>,
    has_older_events: bool,
    has_newer_events: bool,
    excluded: Option<usize>,
    exclusion_rows: Vec<(String, String)>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum TargetFilter {
    #[default]
    All,
    Running,
    Failed,
    Done,
}

impl TargetFilter {
    fn accepts(self, status: &str) -> bool {
        match self {
            Self::All => true,
            Self::Running => matches!(status, "queued" | "running"),
            Self::Failed => matches!(status, "failed" | "cancelled"),
            Self::Done => matches!(status, "succeeded" | "skipped"),
        }
    }
}

#[derive(Default)]
pub struct History {
    pub(super) return_tab: usize,
    demo_log: Vec<RunDetail>,
    demo_sequence: u64,
    backup: BackupUi,
    queue: Queue,
    monitor: Option<Box<History>>,
    target_filter: TargetFilter,
    path: String,
    initialized: bool,
    search: String,
    status_filter: Option<&'static str>,
    pub(super) export_requested: bool,
    runs: Vec<RunSummary>,
    loaded_path: String,
    stale: bool,
    reveal: bool,
    selected_run_id: Option<String>,
    detail: Option<RunDetail>,
    detached: Option<RunDetail>,
    detached_native: bool,
    detached_retry: Option<(String, String)>,
    error: Option<String>,
    loaded: bool,
    more: bool,
    archive: Option<&'static str>,
    followed: String,
    next_refresh: Option<std::time::Instant>,
    pending: Option<std::sync::mpsc::Receiver<LoadedDetail>>,
}

use super::schedule_ui::Activity;
use droidhub_core::reports::Active;

pub(super) struct RunItemSummary {
    pub run_id: String,
    #[allow(dead_code)]
    pub scenario: String,
    pub title: String,
    pub phones: String,
    pub status: String,
    pub status_color: Color32,
    pub kind: super::catalog::ScenarioKind,
    pub progress: String,
    pub subtitle: String,
    #[allow(dead_code)]
    pub cancelling: bool,
    pub is_running: bool,
    pub is_queued: bool,
}

struct ActiveRow {
    job: Option<String>,
    run: Active,
    phones: Vec<String>,
    created: i64,
}
impl std::ops::Deref for ActiveRow {
    type Target = Active;
    fn deref(&self) -> &Active {
        &self.run
    }
}
impl ActiveRow {
    fn belongs_to(&self, job: &Activity) -> bool {
        self.total == 1
            && self
                .job
                .as_ref()
                .is_some_and(|key| job.matches(key, &self.scenario, &self.phones))
    }
    fn phone_names(&self, alias: &impl Fn(&str) -> String) -> String {
        let mut names = self
            .phones
            .iter()
            .map(|serial| {
                let name = alias(serial);
                if name.is_empty() {
                    serial.clone()
                } else {
                    name
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        if self.total > self.phones.len() {
            names.push_str(&format!(" +{}", self.total - self.phones.len()));
        }
        names
    }
}
#[cfg(test)]
fn active_runs(path: &std::path::Path) -> Result<Vec<ActiveRow>, String> {
    active_attempts(path, &[])
}
fn active_attempts(path: &std::path::Path, jobs: &[String]) -> Result<Vec<ActiveRow>, String> {
    if !path.try_exists().map_err(|_| "Журнал недоступен")? {
        return Ok(Vec::new());
    }
    let mut db = open_db(path.to_str().ok_or("Некорректный путь к журналу")?)?;
    let mut read = || -> rusqlite::Result<Vec<ActiveRow>> {
        let tx = db.transaction()?;
        let runs = droidhub_core::reports::active(&tx)?;
        let mut attempts = std::collections::BTreeMap::new();
        if !runs.is_empty() {
            for job in jobs {
                if let Some(run) = droidhub_core::scheduler::active_attempt(&tx, job) {
                    attempts.insert(run, job.clone());
                }
            }
        }
        let mut details = tx.prepare("SELECT t.device_id, r.created_at FROM run_targets t JOIN runs r USING(run_id) WHERE t.run_id=?1 ORDER BY t.device_id LIMIT 2")?;
        let mut rows = Vec::with_capacity(runs.len());
        for run in runs {
            let mut records = details.query([&run.id])?;
            let mut phones = Vec::new();
            let mut created = 0;
            while let Some(record) = records.next()? {
                phones.push(record.get(0)?);
                created = record.get(1)?;
            }
            rows.push(ActiveRow {
                job: attempts.remove(&run.id),
                run,
                phones,
                created,
            });
        }
        Ok(rows)
    };
    read().map_err(|e| db_error(&e, "Не удалось прочитать очередь"))
}
#[derive(Default)]
struct Queue {
    schedule_selection: Option<String>,
    rows: Vec<ActiveRow>,
    selected: Option<String>,
    error: Option<String>,
    pending: Option<std::sync::mpsc::Receiver<Result<Vec<ActiveRow>, String>>>,
    next: Option<std::time::Instant>,
}
impl Queue {
    fn follow_selection(&mut self, scheduled: &[Activity]) {
        let matches_selection =
            |job: &&Activity| self.schedule_selection.as_deref() == Some(job.selection_key());
        if let Some(job) = scheduled.iter().find(matches_selection) {
            if let Some(row) = self.rows.iter().find(|row| row.belongs_to(job)) {
                self.selected = Some(row.id.clone());
                self.schedule_selection = None;
            }
        } else {
            self.schedule_selection = None;
        }
    }

    fn replace(&mut self, rows: Vec<ActiveRow>) {
        self.rows = rows;
        if !self
            .rows
            .iter()
            .any(|row| Some(&row.id) == self.selected.as_ref())
        {
            self.selected = None;
        }
    }
    fn poll(&mut self, ui: &mut egui::Ui, scheduled: &[Activity]) {
        use std::{sync::mpsc, time::Instant};
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(Ok(rows)) => {
                    self.replace(rows);
                    self.error = None;
                    self.pending = None;
                }
                Ok(Err(e)) => {
                    self.error = Some(e);
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.error = Some("Обновление очереди прервано".into());
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if self.pending.is_none() && self.next.is_none_or(|t| Instant::now() >= t) {
            let ctx = ui.ctx().clone();
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            self.next = Some(Instant::now() + Duration::from_secs(2));
            let jobs: Vec<String> = scheduled
                .iter()
                .filter_map(|s| s.fingerprint().map(str::to_owned))
                .collect();
            std::thread::spawn(move || {
                let path = super::runner::path();
                let result = active_attempts(&path, &[]).and_then(|rows| {
                    if rows.is_empty() {
                        return Ok(rows);
                    }
                    super::runner::resume(&path)
                        .map_err(|_| "Ошибка восстановления очереди".to_owned())?;
                    active_attempts(&path, &jobs)
                });
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        }
        if let Some(t) = self.next {
            ui.ctx().request_repaint_after(
                t.saturating_duration_since(Instant::now())
                    .max(Duration::from_millis(100)),
            );
        }
    }

    fn show(
        &mut self,
        ui: &mut egui::Ui,
        actions: &mut super::actions::Actions,
        allowed: bool,
        alias: impl Fn(&str) -> String,
        scheduled: &[Activity],
    ) -> Option<String> {
        if let Some(e) = &self.error {
            ui.colored_label(crate::chrome::colors().error, e);
            return None;
        }
        self.follow_selection(scheduled);
        let mut open = false;
        ui.add_space(6.);
        let count = if allowed {
            self.rows.len()
                + scheduled
                    .iter()
                    .filter(|j| !self.rows.iter().any(|r| r.belongs_to(j)))
                    .count()
        } else {
            0
        };
        if count == 0 {
            ui.add_space(6.);
            super::chrome::surface().show(ui, |ui| {
                let height = (ui.ctx().screen_rect().height() - 320.).clamp(150., 280.);
                ui.set_width(ui.available_width());
                ui.set_min_height(height);
                ui.add_space((height * 0.34 - 36.).max(12.));
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(if self.pending.is_some() {
                            "Загружаем скрипты…"
                        } else {
                            "Пока нет запущенных скриптов"
                        })
                        .font(super::chrome::bold(ui, 16.)),
                    );
                    ui.add_space(4.);
                    ui.weak("Нажмите «Новый запуск» и выберите, что сделать на телефоне.");
                });
            });
            return None;
        }
        ui.add_space(6.);
        egui::Frame::group(ui.style())
            .corner_radius(10)
            .stroke(egui::Stroke::new(1_f32, crate::chrome::colors().line))
            .fill(crate::chrome::colors().surface)
            .inner_margin(10)
            .show(ui, |ui| {
                let width = ui.available_width();
                ui.set_width(width);
                let height = (ui.ctx().screen_rect().height() * 0.25).clamp(120., 200.);
                let list = RunList {
                    id: "active-runs",
                    headings: ["Сценарий", "Телефоны", "Состояние", "Прогресс"],
                    widths: [0.32, 0.26, 0.23, 0.19],
                    height,
                    enabled: allowed,
                    reveal: false,
                };
                let jobs = scheduled
                    .iter()
                    .filter(|j| !self.rows.iter().any(|r| r.belongs_to(j)))
                    .collect::<Vec<_>>();
                let selected = self
                    .rows
                    .iter()
                    .position(|r| Some(&r.id) == self.selected.as_ref())
                    .or_else(|| {
                        jobs.iter()
                            .position(|j| {
                                Some(j.selection_key()) == self.schedule_selection.as_deref()
                            })
                            .map(|i| i + self.rows.len())
                    });
                let normal = ui.visuals().text_color();
                let (choice, activate) = list.show(ui, count, selected, |i| {
                    if let Some(row) = self.rows.get(i) {
                        let job = scheduled.iter().find(|job| row.belongs_to(job));
                        let status = if row.cancelling {
                            "Отмена запрошена"
                        } else {
                            status_title(&row.status)
                        };
                        ListRow {
                            key: egui::Id::new(("run", &row.id)),
                            status: status_color(&row.status),
                            note: job.map(|j| j.note.clone()),
                            cells: [
                                scenario_title(&row.scenario).to_owned(),
                                row.phone_names(&alias),
                                status.into(),
                                job.map_or_else(
                                    || format!("{} из {} телеф.", row.done, row.total),
                                    |j| j.cells[3].clone(),
                                ),
                            ],
                        }
                    } else {
                        let job = jobs[i - self.rows.len()];
                        ListRow {
                            key: egui::Id::new(("schedule", job.selection_key())),
                            status: normal,
                            note: Some(job.note.clone()),
                            cells: job.cells.clone(),
                        }
                    }
                });
                if let Some(i) = choice {
                    self.selected = self.rows.get(i).map(|row| row.id.clone());
                    self.schedule_selection = i
                        .checked_sub(self.rows.len())
                        .map(|idx| jobs[idx].selection_key().to_owned());
                }
                open = activate;
            });
        let current = self
            .rows
            .iter()
            .find(|r| allowed && Some(&r.id) == self.selected.as_ref());
        ui.horizontal_wrapped(|ui| {
            if let Some(job) = scheduled.iter().find(|job| {
                current.is_some_and(|row| row.belongs_to(job))
                    || self.schedule_selection.as_deref() == Some(job.selection_key())
            }) {
                ui.weak(&job.note);
            } else if let Some(row) = current {
                ui.weak(format!("Создан · {}", format_time(row.created)))
                    .on_hover_text(&row.id);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(row) = current {
                    open |= ui.add(super::chrome::primary("Открыть отчёт")).clicked();
                    let can_cancel = !row.cancelling && !actions.busy();
                    if ui
                        .add_enabled(
                            can_cancel,
                            super::chrome::destructive_if(can_cancel, "Отменить"),
                        )
                        .clicked()
                    {
                        actions.submit(ui, serde_json::json!({"op":"cancel","run_id":row.id}));
                        self.next = None;
                    }
                }
            });
        });
        current.filter(|_| open).map(|r| r.id.clone())
    }
}

impl History {
    pub(super) fn transfer_report_requests(&mut self, view: &mut Self) {
        if let Some(snapshot) = view.detached.take() {
            self.detached = Some(snapshot);
            self.detached_native = view.detached_native;
        }
        if let Some(request) = view.detached_retry.take() {
            self.detached_retry = Some(request);
        }
    }
    pub(super) fn following(id: &str) -> Self {
        Self {
            path: super::runner::path().to_string_lossy().into_owned(),
            selected_run_id: Some(id.into()),
            ..Default::default()
        }
    }

    pub(super) fn report_title(&self) -> &str {
        self.detail
            .as_ref()
            .map_or("Отчёт запуска", |d| scenario_title(&d.scenario))
    }

    fn label_targets(
        &mut self,
        native: bool,
        rows: &[serde_json::Value],
        alias: impl Fn(&str) -> String,
    ) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        if !native && !detail.simulated {
            return;
        }
        for target in &mut detail.targets {
            if target.title.is_empty() {
                target.title = phone_title(&target.device_id, &alias(&target.device_id), rows);
            }
        }
    }

    pub(super) fn render_report(
        &mut self,
        ui: &mut egui::Ui,
        actions: &mut super::actions::Actions,
        rows: &[serde_json::Value],
        alias: impl Fn(&str) -> String,
        allowed: bool,
    ) -> bool {
        self.poll_active(ui.ctx());
        let Some(id) = self.selected_run_id.clone() else {
            return true;
        };
        let native = allowed
            && self.archive.is_none()
            && !self
                .detail
                .as_ref()
                .is_some_and(|d| super::catalog::archived(&d.scenario))
            && std::path::Path::new(&self.path) == super::runner::path();
        self.label_targets(native, rows, alias);
        let mut new_run = false;
        let mut back = false;
        super::chrome::toolbar(ui, |ui| {
            if ui
                .button(if self.return_tab == 2 {
                    "← История"
                } else {
                    "← Мои скрипты"
                })
                .clicked()
            {
                back = true;
            }
            ui.add_space(4.);
            ui.label(RichText::new("Отчёт запуска").font(super::chrome::bold(ui, 19.)));
            super::chrome::trailing(ui, |ui| {
                new_run = ui.add(crate::chrome::primary("Новый запуск")).clicked();
                if let Some(detail) = &self.detail {
                    if ui.button("В отдельном окне").clicked() {
                        self.detached = Some(detail.clone());
                        self.detached_native = native;
                        ui.ctx().request_repaint();
                    }
                }
            });
        });
        if new_run {
            self.return_tab = 1;
        }
        if new_run || back {
            return true;
        }
        ui.add_space(6.);
        if let Some(message) = &self.error {
            ui.colored_label(crate::chrome::colors().error, message);
            if ui
                .add_enabled(
                    self.pending.is_none(),
                    egui::Button::new("Повторить чтение"),
                )
                .clicked()
            {
                self.fetch_latest(ui.ctx(), id.clone());
            }
        }
        let Some(detail) = self.detail.clone() else {
            if self.pending.is_none() && self.error.is_none() {
                self.fetch_latest(ui.ctx(), id);
            }
            if self.pending.is_some() {
                ui.weak("Загрузка отчёта…");
            }
            return false;
        };
        let active = matches!(detail.status.as_str(), "queued" | "running");
        let total_t = detail.targets.len();
        let running_t = detail
            .targets
            .iter()
            .filter(|t| matches!(t.status.as_str(), "queued" | "running"))
            .count();
        let failed_t = detail
            .targets
            .iter()
            .filter(|t| matches!(t.status.as_str(), "failed" | "cancelled"))
            .count();
        let done_t = detail
            .targets
            .iter()
            .filter(|t| matches!(t.status.as_str(), "succeeded" | "skipped"))
            .count();
        super::chrome::surface().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.;
            ui.horizontal_wrapped(|ui| {
                super::chrome::status_pill(
                    ui,
                    status_title(&detail.status),
                    status_kind(&detail.status),
                );
                if active {
                    if let Some(elapsed) = elapsed_label(detail.created_at) {
                        ui.label(
                            RichText::new(if detail.status == "queued" {
                                format!("Ожидает {elapsed}")
                            } else {
                                format!("С запуска {elapsed}")
                            })
                            .font(egui::FontId::monospace(12.5))
                            .color(crate::chrome::colors().text),
                        );
                    }
                }
                report_identity(ui, &detail, native);
                super::chrome::trailing(ui, |ui| {
                    if native
                        && active
                        && ui
                            .add_enabled(
                                !actions.busy(),
                                super::chrome::destructive_if(!actions.busy(), "Отменить запуск"),
                            )
                            .clicked()
                    {
                        actions.submit(ui, serde_json::json!({"op":"cancel","run_id":id}));
                    }
                });
            });
            report_summary(ui, &detail);
            if active && total_t > 0 {
                let (frac, label) = smart_progress(&detail);
                super::chrome::progress_bar(ui, frac, &label);
            }
            if total_t > 1 {
                ui.separator();
                render_target_filters(
                    ui,
                    &mut self.target_filter,
                    total_t,
                    running_t,
                    failed_t,
                    done_t,
                );
            }
        });
        ui.add_space(8.);
        manual_note(ui, &detail);
        for target in detail
            .targets
            .iter()
            .filter(|t| self.target_filter.accepts(&t.status))
        {
            if let Err(err) =
                show_target_warmup_actions(ui, &self.path, &detail, target, rows, native)
            {
                self.error = Some(err);
            }
            if target_card(ui, &detail, target, native, true) {
                self.detached_retry = Some((id.clone(), target.device_id.clone()));
            }
            ui.add_space(6.);
        }
        if !detail.events.is_empty() {
            render_event_feed(ui, &detail.events, &detail.run_id);
        }
        false
    }

    pub(super) fn poll_active_summaries(
        &mut self,
        ui: &mut egui::Ui,
        allowed: bool,
        alias: &impl Fn(&str) -> String,
        schedule: &super::schedule_ui::Panel,
        plans: &super::warmup_plans_ui::WarmupPlansPanel,
    ) -> (Vec<RunItemSummary>, Vec<Activity>, Option<String>, bool) {
        if !allowed {
            return (Vec::new(), Vec::new(), None, false);
        }
        let scheduled = schedule.activity(alias);
        self.queue.poll(ui, &scheduled);
        self.queue.rows.retain(|row| !plans.includes_run(&row.id));
        if !self
            .queue
            .rows
            .iter()
            .any(|r| self.queue.selected.as_ref() == Some(&r.id))
        {
            self.queue.selected = None;
        }
        let runs = self
            .queue
            .rows
            .iter()
            .map(|row| {
                let status = if row.cancelling {
                    "Отмена запрошена".to_owned()
                } else {
                    status_title(&row.status).to_owned()
                };
                let kind = super::catalog::ScenarioKind::for_scenario(&row.scenario);
                let progress = if row.total == 1 {
                    match row.status.as_str() {
                        "running" => "идёт".to_owned(),
                        "queued" => "в очереди".to_owned(),
                        _ => format!("{}/{}", row.done, row.total),
                    }
                } else {
                    format!("{}/{} тел.", row.done, row.total)
                };
                let created_text = elapsed_label(row.created)
                    .map(|e| format!("в работе {e}"))
                    .unwrap_or_else(|| format_time(row.created));
                RunItemSummary {
                    run_id: row.id.clone(),
                    scenario: row.scenario.clone(),
                    title: scenario_title(&row.scenario).to_owned(),
                    phones: row.phone_names(alias),
                    status,
                    status_color: status_color(&row.status),
                    kind,
                    progress,
                    subtitle: created_text,
                    cancelling: row.cancelling,
                    is_running: row.status == "running",
                    is_queued: row.status == "queued",
                }
            })
            .collect::<Vec<_>>();
        let jobs = scheduled
            .into_iter()
            .filter(|j| !self.queue.rows.iter().any(|r| r.belongs_to(j)))
            .collect();
        let error = self.queue.error.clone();
        let loading = self.queue.pending.is_some();
        (runs, jobs, error, loading)
    }

    pub(super) fn show_run_inspector(
        &mut self,
        ui: &mut egui::Ui,
        run_id: &str,
        actions: &mut super::actions::Actions,
        rows: &[serde_json::Value],
        alias: &impl Fn(&str) -> String,
        tab: &mut usize,
    ) {
        let needs_new = self
            .monitor
            .as_ref()
            .is_none_or(|m| m.selected_run_id.as_deref() != Some(run_id));
        if needs_new {
            let mut m = Self::following(run_id);
            m.load();
            self.monitor = Some(Box::new(m));
        }
        let Some(monitor) = self.monitor.as_mut() else {
            return;
        };
        monitor.poll_active(ui.ctx());
        monitor.label_targets(true, rows, alias);
        let Some(detail) = monitor.detail.clone() else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Загружаем ход запуска…");
            });
            return;
        };
        let active = matches!(detail.status.as_str(), "queued" | "running");
        let cancelling = self
            .queue
            .rows
            .iter()
            .any(|r| r.id == detail.run_id && r.cancelling);
        let kind = super::catalog::ScenarioKind::for_scenario(&detail.scenario);
        let (pill_fg, pill_bg, pill_border) = kind.pill_colors();

        super::chrome::toolbar(ui, |ui| {
            ui.label(
                RichText::new(scenario_title(&detail.scenario)).font(super::chrome::bold(ui, 16.5)),
            );
            super::chrome::pill(ui, kind.badge(), pill_fg, pill_bg, pill_border);
            super::chrome::trailing(ui, |ui| {
                super::chrome::status_pill(
                    ui,
                    if cancelling {
                        "Отмена…"
                    } else {
                        status_title(&detail.status)
                    },
                    status_kind(&detail.status),
                );
            });
        });

        ui.horizontal_wrapped(|ui| {
            let phone_list = detail
                .targets
                .iter()
                .map(|t| {
                    if t.title.is_empty() {
                        t.device_id.clone()
                    } else {
                        t.title.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            if !phone_list.is_empty() {
                ui.weak(phone_list);
            }
            if active {
                if let Some(elapsed) = elapsed_label(detail.created_at) {
                    ui.label(
                        RichText::new(if detail.status == "queued" {
                            format!("· Ожидает {elapsed}")
                        } else {
                            format!("· В работе {elapsed}")
                        })
                        .font(egui::FontId::monospace(12.))
                        .color(crate::chrome::colors().muted),
                    );
                }
            }
        });

        let total = detail.targets.len();
        let running = detail
            .targets
            .iter()
            .filter(|t| matches!(t.status.as_str(), "queued" | "running"))
            .count();
        let failed = detail
            .targets
            .iter()
            .filter(|t| matches!(t.status.as_str(), "failed" | "cancelled"))
            .count();
        let done = detail
            .targets
            .iter()
            .filter(|t| matches!(t.status.as_str(), "succeeded" | "skipped"))
            .count();
        if total > 0 {
            ui.add_space(6.);
            let (frac, label) = smart_progress(&detail);
            super::chrome::progress_bar(ui, frac, &label);
        }

        ui.add_space(8.);
        ui.horizontal_wrapped(|ui| {
            if active {
                let can_cancel = !cancelling && !actions.busy();
                if ui
                    .add_enabled(
                        can_cancel,
                        super::chrome::destructive_if(can_cancel, "Отменить"),
                    )
                    .clicked()
                {
                    actions.submit(
                        ui,
                        serde_json::json!({"op":"cancel","run_id":detail.run_id}),
                    );
                    self.queue.next = None;
                }
            }
            if ui.add(super::chrome::primary("Открыть отчёт")).clicked() {
                actions.open_report(Self::following(&detail.run_id));
                *tab = 3;
            }
            if ui.button("В отдельном окне").clicked() {
                self.detached = Some(detail.clone());
                self.detached_native = true;
                ui.ctx().request_repaint();
            }
        });

        for target in &detail.targets {
            if let Err(err) =
                show_target_warmup_actions(ui, &monitor.path, &detail, target, rows, true)
            {
                monitor.error = Some(err);
            }
        }
        if total > 1 {
            ui.add_space(6.);
            render_target_filters(ui, &mut monitor.target_filter, total, running, failed, done);
        }
        ui.add_space(6.);
        for target in detail
            .targets
            .iter()
            .filter(|t| monitor.target_filter.accepts(&t.status))
        {
            let _ = target_card(ui, &detail, target, true, false);
        }

        ui.add_space(8.);
        ui.label(
            RichText::new(format!("История шагов ({})", detail.events.len()))
                .font(super::chrome::bold(ui, 13.5))
                .color(crate::chrome::colors().text),
        );
        ui.add_space(4.);
        let step_events: Vec<super::warmup_plans_ui::StepEvent> = detail
            .events
            .iter()
            .map(|e| super::warmup_plans_ui::StepEvent {
                step_id: e.step_id.clone(),
                status: e.status.clone(),
                code: e.code.clone(),
                created_at: e.created_at,
            })
            .collect();
        super::warmup_plans_ui::render_step_timeline(
            ui,
            &step_events,
            ("inspector-steps", &detail.run_id),
            if kind == super::catalog::ScenarioKind::Continuous {
                360.
            } else {
                260.
            },
        );
    }

    pub(super) fn active(
        &mut self,
        ui: &mut egui::Ui,
        actions: &mut super::actions::Actions,
        allowed: bool,
        rows: &[serde_json::Value],
        alias: impl Fn(&str) -> String,
        tab: &mut usize,
        schedule: &super::schedule_ui::Panel,
        plans: &super::warmup_plans_ui::WarmupPlansPanel,
    ) {
        let scheduled = if allowed {
            schedule.activity(&alias)
        } else {
            Vec::new()
        };
        if allowed {
            self.queue.poll(ui, &scheduled);
            self.queue.rows.retain(|row| !plans.includes_run(&row.id));
            if !self
                .queue
                .rows
                .iter()
                .any(|r| self.queue.selected.as_ref() == Some(&r.id))
            {
                self.queue.selected = None;
            }
            if self.queue.rows.is_empty()
                && scheduled.is_empty()
                && plans.has_content()
                && self.queue.error.is_none()
            {
                self.monitor = None;
                return;
            }
        }
        let has_active_items = allowed && (!self.queue.rows.is_empty() || !scheduled.is_empty());
        let split = has_active_items && ui.available_width() >= 900.;

        if split {
            let left_w = (ui.available_width() * 0.37).clamp(310., 400.);
            let mut open_report_id = None;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.;
                ui.vertical(|ui| {
                    ui.set_width(left_w);
                    open_report_id = self.queue.show(ui, actions, allowed, &alias, &scheduled);
                });
                if open_report_id.is_none() {
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        self.render_live_monitor(ui, actions, rows, &alias, tab);
                    });
                }
            });
            if let Some(id) = open_report_id {
                actions.open_report(Self::following(&id));
                *tab = 3;
            }
            return;
        }

        if let Some(id) = self.queue.show(ui, actions, allowed, &alias, &scheduled) {
            actions.open_report(Self::following(&id));
            *tab = 3;
            return;
        }
        if !allowed {
            self.monitor = None;
            return;
        }
        ui.add_space(8.);
        self.render_live_monitor(ui, actions, rows, &alias, tab);
    }

    fn render_live_monitor(
        &mut self,
        ui: &mut egui::Ui,
        actions: &mut super::actions::Actions,
        rows: &[serde_json::Value],
        alias: &impl Fn(&str) -> String,
        tab: &mut usize,
    ) {
        if self.queue.selected.is_none()
            && self.queue.schedule_selection.is_none()
            && !self.queue.rows.is_empty()
        {
            self.queue.selected = self.queue.rows.first().map(|r| r.id.clone());
        }
        let Some(selected_id) = self.queue.selected.clone() else {
            self.monitor = None;
            return;
        };
        let needs_new = self
            .monitor
            .as_ref()
            .is_none_or(|m| m.selected_run_id.as_deref() != Some(selected_id.as_str()));
        if needs_new {
            let mut m = Self::following(&selected_id);
            m.load();
            self.monitor = Some(Box::new(m));
        }
        let Some(monitor) = self.monitor.as_mut() else {
            return;
        };
        monitor.poll_active(ui.ctx());
        monitor.label_targets(true, rows, alias);
        let Some(detail) = monitor.detail.clone() else {
            super::chrome::surface().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.weak("Загружаем ход запуска…");
            });
            return;
        };
        let active = matches!(detail.status.as_str(), "queued" | "running");
        super::chrome::surface().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 8.;
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(scenario_title(&detail.scenario))
                        .font(super::chrome::bold(ui, 16.)),
                );
                super::chrome::status_pill(
                    ui,
                    status_title(&detail.status),
                    status_kind(&detail.status),
                );
                if active {
                    if let Some(elapsed) = elapsed_label(detail.created_at) {
                        ui.label(
                            RichText::new(if detail.status == "queued" {
                                format!("Ожидает {elapsed}")
                            } else {
                                format!("С запуска {elapsed}")
                            })
                            .font(egui::FontId::monospace(12.))
                            .color(crate::chrome::colors().muted),
                        );
                    }
                }
                super::chrome::trailing(ui, |ui| {
                    if ui.button("В отдельном окне").clicked() {
                        self.detached = Some(detail.clone());
                        self.detached_native = true;
                        ui.ctx().request_repaint();
                    }
                    if ui
                        .add(super::chrome::primary("Открыть полностью"))
                        .clicked()
                    {
                        actions.open_report(Self::following(&selected_id));
                        *tab = 3;
                    }
                });
            });
            let total = detail.targets.len();
            let running = detail
                .targets
                .iter()
                .filter(|t| matches!(t.status.as_str(), "queued" | "running"))
                .count();
            let failed = detail
                .targets
                .iter()
                .filter(|t| matches!(t.status.as_str(), "failed" | "cancelled"))
                .count();
            let done = detail
                .targets
                .iter()
                .filter(|t| matches!(t.status.as_str(), "succeeded" | "skipped"))
                .count();
            if total > 0 {
                let (frac, label) = smart_progress(&detail);
                super::chrome::progress_bar(ui, frac, &label);
            }
            for target in &detail.targets {
                if let Err(err) =
                    show_target_warmup_actions(ui, &monitor.path, &detail, target, rows, true)
                {
                    monitor.error = Some(err);
                }
            }
            if total > 1 {
                render_target_filters(ui, &mut monitor.target_filter, total, running, failed, done);
            }
            for target in detail
                .targets
                .iter()
                .filter(|t| monitor.target_filter.accepts(&t.status))
            {
                let _ = target_card(ui, &detail, target, true, false);
            }
            if !detail.events.is_empty() {
                render_event_feed(ui, &detail.events, &detail.run_id);
            }
        });
    }
    pub fn has_selection(&self) -> bool {
        self.detail.is_some()
    }
    pub fn support_run(&self) -> Option<serde_json::Value> {
        let detail = self.detail.as_ref()?;
        let statuses = ["queued", "running", "succeeded", "failed", "cancelled"];
        if detail.targets.len() > 10000
            || (!statuses.contains(&detail.status.as_str()) && detail.status != "partial")
        {
            return None;
        }
        let mut targets = Vec::new();
        for (i, t) in detail.targets.iter().enumerate() {
            if !statuses.contains(&t.status.as_str()) {
                return None;
            }
            let mut result = serde_json::json!({"code":t.code.as_deref().filter(|v|CODES.contains(v)),
            "step":t.step.as_deref().filter(|v|STEPS.contains(v)),
            "last_ok_step":t.last_ok_step.as_deref().filter(|v|STEPS.contains(v)),
            "safe_retry":t.safe_retry,"battery":t.battery});
            if let Some(steps) = &t.steps {
                // Keep the existing support ZIP limited to stage names, states and codes.
                let mut minimal = steps.clone();
                for step in &mut minimal {
                    if let Some(fields) = step.as_object_mut() {
                        fields.remove("summary");
                    }
                }
                result["steps"] = serde_json::Value::Array(minimal);
            }
            if t.missing_result {
                result = serde_json::Value::Null;
            }
            targets.push(serde_json::json!({"device_label":format!("Device {}",i+1),"status":t.status,"result":result}));
        }
        let mut run = serde_json::json!({"status":detail.status,"targets":targets});
        if let Some(n) = detail.excluded {
            run["scope"] = serde_json::json!({"route":"usb","excluded_count":n});
        }
        Some(run)
    }

    pub(super) fn enter_tab(&mut self, tab: usize) {
        match tab {
            0 => self.queue.next = None,
            2 if self.initialized && self.loaded => self.reload(),
            _ => {}
        }
    }

    pub(super) fn choose_archive(&mut self, id: &'static str, run: &str) {
        self.clear_journal();
        self.initialized = true;
        self.path = default_journal_path().to_string_lossy().into_owned();
        self.archive = Some(id);
        self.followed = run.to_owned();
        self.search.clear();
        self.status_filter = None;
    }
    pub(super) fn demo_archive(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(id) = self.archive else { return false };
        let (step, code) = if self.google_archive() {
            ("plan_check", "WARMUP_PLAN_PAUSED")
        } else {
            ("account_lookup", "ACCOUNT_NOT_ASSIGNED")
        };
        let detail = RunDetail {
            scenario: id.into(),
            run_id: "demo".into(),
            status: "failed".into(),
            created_at: 1767225600000,
            targets: vec![TargetInfo {
                device_id: "DEMO-01".into(),
                status: "failed".into(),
                step: Some(step.into()),
                code: Some(code.into()),
                steps: Some(vec![
                    serde_json::json!({"id":step,"status":"failed","code":code}),
                ]),
                ..Default::default()
            }],
            ..Default::default()
        };
        if ui.button("Вся история").clicked() {
            self.archive = None;
            return false;
        }
        ui.strong("Демо · пример архивного отчёта. Журнал Desktop не читается.");
        draw_snapshot(ui, &detail, false, &mut None);
        true
    }
    pub(super) fn google_archive(&self) -> bool {
        self.archive == Some("google_warmup")
    }
    fn reload(&mut self) {
        let path = std::path::Path::new(&self.path);
        if path == super::runner::path() && matches!(path.try_exists(), Ok(false)) {
            self.clear_journal();
            self.loaded = true;
        } else {
            self.load();
        }
    }

    fn clear_journal(&mut self) {
        self.loaded = false;
        self.loaded_path.clear();
        self.stale = false;
        self.reveal = true;
        self.pending = None;
        self.next_refresh = None;
        self.selected_run_id = None;
        self.detail = None;
        self.runs.clear();
        self.error = None;
        self.more = false;
        self.export_requested = false;
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        actions: &mut super::actions::Actions,
        bindings: &serde_json::Value,
        rows: &[serde_json::Value],
        alias: impl Fn(&str) -> String,
        allowed: bool,
    ) -> bool {
        if !allowed {
            ui.weak("История доступна в режиме USB и в деморежиме.");
            return false;
        }
        if !self.initialized {
            self.path = super::runner::path().to_string_lossy().into_owned();
            self.initialized = true;
            self.reload();
        }

        if allowed && !actions.run.is_empty() && actions.run != self.followed {
            self.queue.next = None;
            self.archive = None;
            self.followed = actions.run.clone();
            self.path = super::runner::path().to_string_lossy().into_owned();
            self.selected_run_id = Some(actions.run.clone());
            self.search.clear();
            self.status_filter = None;
            self.load();
        }
        self.poll_active(ui.ctx());
        let mut load_clicked = false;
        if let Some(id) = self.archive {
            ui.heading(scenario_title(id));
            ui.weak("Архив предыдущей версии");
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button(if self.loaded {
                        "Обновить архив"
                    } else {
                        "Прочитать журнал"
                    })
                    .clicked()
                {
                    load_clicked = true;
                }
                if ui.button("Вся история").clicked() {
                    self.clear_journal();
                    self.archive = None;
                    self.search.clear();
                    self.status_filter = None;
                    self.path = super::runner::path().to_string_lossy().into_owned();
                    load_clicked = true;
                }
            });
        }
        ui.collapsing(
            "Файл журнала и резервное копирование",
            |ui| {
                ui.horizontal(|ui| {
                    for (title, p) in [
                        ("Текущий журнал", super::runner::path()),
                        ("Журнал Desktop 1.0.60", default_journal_path()),
                    ] {
                        if ui.button(title).clicked() {
                            if std::path::Path::new(&self.path) != p {
                                self.selected_run_id = None;
                            }
                            self.path = p.to_string_lossy().into_owned();
                            load_clicked = true;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Файл журнала:");
                    let width = (ui.available_width() - 130.).max(240.);
                    let response = ui.add(
                        egui::TextEdit::singleline(&mut self.path)
                            .hint_text("Путь к script-runs.sqlite3")
                            .desired_width(width),
                    );
                    if response.changed() {
                        self.clear_journal();
                    }
                    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        load_clicked = true;
                    }
                    if ui.button("Загрузить").clicked() {
                        load_clicked = true;
                    }
                });
                self.backup.show(ui, expand_home(self.path.trim()));
            },
        );
        if load_clicked {
            self.reload();
        }
        self.filters(ui, true);
        if let Some(error) = &self.error {
            ui.colored_label(
                crate::chrome::colors().error,
                format!("Ошибка чтения журнала: {error}"),
            );
            if ui.button("Повторить чтение").clicked() {
                self.reload();
            }
            ui.add_space(6.);
        }
        if !self.loaded {
            if self.archive.is_some() {
                ui.weak(
                    "По умолчанию выбран журнал Desktop 1.0.60. Другой файл можно выбрать выше.",
                );
                return false;
            }
            ui.weak("Укажите путь и нажмите «Загрузить», чтобы показать последние 100 запусков.");
            return false;
        }
        if self.runs.is_empty() {
            if self.error.is_none() {
                if self.archive.is_some() {
                    ui.weak("В выбранном журнале нет запусков этого сценария.");
                    return false;
                }
                empty_history(ui, false);
            }
            return false;
        }

        let visible = self.visible_runs();
        if self.stale {
            ui.weak("Показаны данные предыдущего чтения. Обновите журнал для работы с отчётами.");
        }
        let mut open_report = false;
        ui.horizontal_wrapped(|ui| {
            if visible.len() != self.runs.len() {
                ui.weak(format!("Показано {} из {}", visible.len(), self.runs.len()));
            }
            if ui
                .add_enabled(
                    self.has_selection(),
                    egui::Button::new("Экспорт диагностики…"),
                )
                .clicked()
            {
                self.export_requested = true;
            }
            open_report = ui
                .add_enabled(
                    self.has_selection(),
                    super::chrome::primary("Открыть отчёт"),
                )
                .clicked();
        });
        if visible.is_empty() {
            ui.label("Нет совпадений.");
        }
        open_report |= self.run_table(ui, &visible);
        ui.horizontal_wrapped(|ui| {
            ui.weak("↑ ↓ — выбор запуска · Enter или двойной клик — открыть отчёт");
            if self.more && !self.stale && ui.button("Загрузить ещё…").clicked() {
                self.load_more();
            }
        });
        if self.stale {
            return false;
        }
        if open_report {
            if let Some(detail) = &self.detail {
                if super::catalog::archived(&detail.scenario) {
                    self.detached = Some(detail.clone());
                    self.detached_native = false;
                    ui.ctx().request_repaint();
                    return false;
                }
                let mut view = Self::following(&detail.run_id);
                view.return_tab = 2;
                view.path = self.path.clone();
                actions.open_report(view);
                return true;
            }
        }
        ui.separator();
        let mut retry = None;
        let mut event_page = None;
        let native = allowed
            && self.archive.is_none()
            && !self
                .detail
                .as_ref()
                .is_some_and(|d| super::catalog::archived(&d.scenario))
            && std::path::Path::new(&self.path) == super::runner::path();
        self.label_targets(native, rows, alias);
        if let Some(detail) = &self.detail {
            if matches!(detail.status.as_str(), "queued" | "running") {
                let done = detail
                    .targets
                    .iter()
                    .filter(|t| !matches!(t.status.as_str(), "queued" | "running"))
                    .count();
                ui.label(format!(
                    "Выполнено {done} из {} · обновление каждую секунду",
                    detail.targets.len()
                ));
            }
            ui.horizontal_wrapped(|ui| {
                ui.strong(summary(detail));
                if ui.button("Открыть снимок отчёта").clicked() {
                    self.detached = Some(detail.clone());
                    self.detached_native = native;
                    ui.ctx().request_repaint();
                }
            });
            manual_note(ui, detail);
            egui::ScrollArea::vertical()
                .id_salt("history_detail")
                .min_scrolled_height(300.)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.heading(scenario_title(&detail.scenario));
                        ui.colored_label(
                            status_color(&detail.status),
                            status_title(&detail.status),
                        );
                    });
                    show_exclusions(ui, detail);
                    ui.monospace(format!("ID: {}", detail.run_id));
                    ui.monospace(format!("Время: {}", format_time(detail.created_at)));
                    ui.monospace(format!("Сценарий: {}", detail.scenario));
                    if let Some(parent) = &detail.parent_run_id {
                        ui.monospace(format!("Повтор запуска: {parent}"));
                    }

                    ui.add_space(8.);
                    ui.strong(format!("Цели ({})", detail.targets.len()));
                    if detail.targets.is_empty() {
                        ui.weak("Целей нет.");
                    }
                    for target in &detail.targets {
                        if target_header(ui, detail, target, native) {
                            retry = Some((detail.run_id.clone(), target.device_id.clone()));
                        }
                        if let Err(err) =
                            show_target_warmup_actions(ui, &self.path, detail, target, rows, native)
                        {
                            self.error = Some(err);
                        }
                        if let Some(steps) = target.steps.as_ref().filter(|v| !v.is_empty()) {
                            ui.push_id((&detail.run_id, &target.device_id), |ui| {
                                egui::CollapsingHeader::new(format!(
                                    "Этапы проверки · {}",
                                    steps.len()
                                ))
                                .id_salt("measurements")
                                .default_open(detail.targets.len() == 1)
                                .show(ui, |ui| show_measurements(ui, target));
                            });
                        } else if target.progress.is_some() {
                            show_measurements(ui, target);
                        }
                    }

                    ui.add_space(8.);
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(format!("События ({})", detail.events.len()));
                        if let (Some(first), Some(last)) =
                            (detail.events_first_cursor, detail.events_last_cursor)
                        {
                            ui.monospace(format!("курсоры: {first}–{last}"));
                        }
                        if ui
                            .add_enabled(
                                detail.has_older_events && detail.events_first_cursor.is_some(),
                                egui::Button::new("Раньше"),
                            )
                            .clicked()
                        {
                            if let Some(first) = detail.events_first_cursor {
                                event_page = Some(EventPage::Older(first));
                            }
                        }
                        if ui
                            .add_enabled(
                                detail.has_newer_events && detail.events_last_cursor.is_some(),
                                egui::Button::new("Позже"),
                            )
                            .clicked()
                        {
                            if let Some(last) = detail.events_last_cursor {
                                event_page = Some(EventPage::Newer(last));
                            }
                        }
                        if ui
                            .add_enabled(detail.has_newer_events, egui::Button::new("Последние"))
                            .clicked()
                        {
                            event_page = Some(EventPage::Latest);
                        }
                    });
                    if detail.events.is_empty() {
                        ui.weak("Событий нет.");
                    }
                    for event in &detail.events {
                        ui.horizontal_wrapped(|ui| {
                            ui.monospace(format_time(event.created_at));
                            ui.colored_label(
                                status_color(&event.status),
                                status_title(&event.status),
                            );
                            ui.monospace(&event.device_id);
                            if let Some(step) = &event.step_id {
                                ui.label(format!("шаг: {step}"));
                            }
                            if let Some(code) = &event.code {
                                ui.monospace(format!("код: {code}"));
                            }
                        });
                    }
                });
        } else if self.selected_run_id.is_some() {
            ui.weak("Не удалось показать подробности выбранного запуска.");
        } else {
            ui.weak("Выберите запуск в списке, чтобы увидеть цели и события.");
        }
        if let Some(page) = event_page {
            self.load_events_page(page);
        }
        if let Some((id, serial)) = retry {
            let result = prepare_retry(&self.path, &id, &serial, actions, bindings);
            self.error = result.err();
            if self.error.is_none() {
                return true;
            }
        }
        false
    }

    fn run_table(&mut self, ui: &mut egui::Ui, visible: &[usize]) -> bool {
        if visible.is_empty() {
            return false;
        }
        let selected = visible
            .iter()
            .position(|&i| self.selected_run_id.as_ref() == Some(&self.runs[i].run_id));
        let list = RunList {
            id: "history_runs",
            headings: [
                "Дата и время",
                "Сценарий",
                "Статус",
                "Телефоны",
                "ID запуска",
            ],
            widths: [0.22, 0.28, 0.16, 0.15, 0.19],
            height: 280.,
            enabled: !self.stale,
            reveal: std::mem::take(&mut self.reveal),
        };
        let (choose, open) = list.show(ui, visible.len(), selected, |pos| {
            let run = &self.runs[visible[pos]];
            ListRow {
                key: egui::Id::new(&run.run_id),
                status: status_color(&run.status),
                note: None,
                cells: [
                    format_time(run.created_at),
                    run.scenario_label(),
                    status_title(&run.status).into(),
                    device_count(run.target_count),
                    run.run_id.clone(),
                ],
            }
        });
        if let Some(pos) = choose {
            let id = self.runs[visible[pos]].run_id.clone();
            if self.selected_run_id.as_ref() != Some(&id) || self.detail.is_none() {
                if !self.demo_log.is_empty() {
                    self.selected_run_id = Some(id.clone());
                    self.detail = self.demo_log.iter().find(|d| d.run_id == id).cloned();
                } else {
                    self.select_run(&id);
                }
            }
        }
        open
    }

    fn filters(&mut self, ui: &mut egui::Ui, allowed: bool) {
        let old_status = self.status_filter;
        super::chrome::toolbar(ui, |ui| {
            if self.archive.is_none() {
                ui.label(RichText::new("История запусков").font(super::chrome::bold(ui, 19.)));
                super::chrome::pill(
                    ui,
                    &self.runs.len().to_string(),
                    crate::chrome::colors().muted,
                    crate::chrome::colors().control,
                    crate::chrome::colors().line,
                );
            }
            super::chrome::trailing(ui, |ui| {
                if allowed && ui.button("Обновить").clicked() {
                    self.reload();
                }
                if (!self.search.is_empty() || self.status_filter.is_some())
                    && ui.button("Сбросить").clicked()
                {
                    self.search.clear();
                    self.reveal = true;
                    self.status_filter = None;
                }
                egui::ComboBox::from_id_salt("history-status")
                    .width(142.)
                    .selected_text(self.status_filter.map_or("Все статусы", status_title))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.status_filter, None, "Все статусы");
                        for status in [
                            "succeeded",
                            "failed",
                            "partial",
                            "cancelled",
                            "running",
                            "queued",
                        ] {
                            ui.selectable_value(
                                &mut self.status_filter,
                                Some(status),
                                status_title(status),
                            );
                        }
                    });
                let find = ui.input_mut(|input| {
                    input.consume_key(egui::Modifiers::COMMAND, egui::Key::F)
                        || input.consume_key(egui::Modifiers::CTRL, egui::Key::F)
                });
                let mut field = egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Поиск по истории")
                    .desired_width(176.)
                    .margin(egui::Margin::symmetric(8, 5))
                    .show(ui);
                self.reveal |= field.response.changed();
                if find {
                    field.response.request_focus();
                    let mut range = egui::text::CCursorRange::default();
                    range.primary.index = self.search.chars().count();
                    field.state.cursor.set_char_range(Some(range));
                    field.state.store(ui.ctx(), field.response.id);
                }
                if (field.response.has_focus() || field.response.lost_focus())
                    && ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    self.search.clear();
                    self.reveal = true;
                    field.response.surrender_focus();
                }
            });
        });
        ui.add_space(6.);

        ui.add_space(6.);

        self.reveal |= old_status != self.status_filter;
    }
    fn visible_runs(&mut self) -> Vec<usize> {
        let visible: Vec<_> = self
            .runs
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                self.status_filter.is_none_or(|status| r.status == status)
                    && matches_search(r, &self.search)
            })
            .map(|(index, _)| index)
            .collect();
        if self
            .selected_run_id
            .as_ref()
            .is_some_and(|id| !visible.iter().any(|&i| self.runs[i].run_id == *id))
        {
            self.selected_run_id = None;
            self.pending = None;
            self.detail = None;
            self.next_refresh = None;
            self.export_requested = false;
        }
        visible
    }

    fn poll_active(&mut self, ctx: &egui::Context) {
        use std::{sync::mpsc, time::Instant};
        let received: Option<Result<LoadedDetail, ()>> = match self.pending.as_ref() {
            None => None,
            Some(rx) => match rx.try_recv() {
                Ok(v) => Some(Ok(v)),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
                Err(mpsc::TryRecvError::Empty) => return,
            },
        };
        if let Some(received) = received {
            self.pending = None;
            match received {
                Ok(loaded) => {
                    let current_is_latest = loaded.path == self.path
                        && self.selected_run_id.as_deref() == Some(loaded.run_id.as_str())
                        && self.detail.as_ref().is_none_or(|detail| {
                            detail.run_id == loaded.run_id && !detail.has_newer_events
                        });
                    if current_is_latest {
                        match loaded.outcome {
                            Ok(detail) => {
                                if let Some(row) =
                                    self.runs.iter_mut().find(|r| r.run_id == detail.run_id)
                                {
                                    row.status = detail.status.clone();
                                }
                                self.detail = Some(detail);
                                self.error = None;
                            }
                            Err(e) => self.error = Some(e),
                        }
                    }
                }
                Err(()) => self.error = Some("Обновление журнала прервано".into()),
            }
        }
        let Some(detail) = self
            .detail
            .as_ref()
            .filter(|d| matches!(d.status.as_str(), "running" | "queued") && !d.has_newer_events)
        else {
            return;
        };
        let now = Instant::now();
        if let Some(t) = self.next_refresh.filter(|t| *t > now) {
            ctx.request_repaint_after(t - now);
            return;
        }
        self.fetch_latest(ctx, detail.run_id.clone());
    }

    fn fetch_latest(&mut self, ctx: &egui::Context, id: String) {
        use std::{sync::mpsc, time::Instant};
        let now = Instant::now();
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.next_refresh = Some(now + Duration::from_secs(1));
        let path = self.path.clone();
        let ctx = ctx.clone();
        let request_path = path.clone();
        let request_run_id = id.clone();
        std::thread::spawn(move || {
            let outcome = load_detail(&path, &id);
            let _ = tx.send(LoadedDetail {
                path: request_path,
                run_id: request_run_id,
                outcome,
            });
            ctx.request_repaint();
        });
    }

    fn load_events_page(&mut self, page: EventPage) {
        let run_id = match self.detail.as_ref() {
            Some(detail) => {
                if matches!(page, EventPage::Older(_)) && !detail.has_older_events {
                    return;
                }
                if matches!(page, EventPage::Newer(_)) && !detail.has_newer_events {
                    return;
                }
                detail.run_id.clone()
            }
            None => return,
        };
        self.pending = None;
        self.next_refresh = None;
        self.error = None;
        match load_detail_page(&self.path, &run_id, page) {
            Ok(detail) => self.detail = Some(detail),
            Err(message) => self.error = Some(message),
        }
    }

    fn load_more(&mut self) {
        let Some(last) = self.runs.last().filter(|_| self.more) else {
            return;
        };
        match load_page(
            &self.path,
            Some((last.created_at, &last.run_id)),
            self.archive,
        ) {
            Ok((rows, more)) => {
                self.runs.extend(rows);
                self.more = more;
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn load(&mut self) {
        let previous = self.selected_run_id.clone();
        let result = load_page(&self.path, None, self.archive);
        if result.is_err() && self.loaded_path == self.path && !self.runs.is_empty() {
            self.pending = None;
            self.next_refresh = None;
            self.detail = None;
            self.export_requested = false;
            self.stale = true;
            self.error = result.err();
            return;
        }
        self.clear_journal();
        self.loaded = true;
        match result {
            Ok((runs, more)) => {
                self.more = more;
                self.loaded_path = self.path.clone();
                self.runs = runs;
                if let Some(previous) = previous {
                    if self.runs.iter().any(|run| run.run_id == previous) {
                        self.select_run(&previous);
                    }
                }
            }
            Err(message) => self.error = Some(message),
        }
    }

    fn select_run(&mut self, run_id: &str) {
        self.export_requested = false;
        self.pending = None;
        self.next_refresh = None;
        self.selected_run_id = Some(run_id.to_string());
        self.error = None;
        match load_detail(&self.path, run_id) {
            Ok(detail) => self.detail = Some(detail),
            Err(message) => {
                self.detail = None;
                self.error = Some(message);
            }
        }
    }
}

fn default_journal_path() -> PathBuf {
    droidhub_core::paths::desktop_import_dir().join("script-runs.sqlite3")
}

fn expand_home(raw: &str) -> PathBuf {
    if raw == "~" {
        return home_dir();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        return home_dir().join(rest);
    }
    PathBuf::from(raw)
}

fn db_error(err: &rusqlite::Error, fallback: &str) -> String {
    match err.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
            "Журнал запусков занят другим процессом. Повторите попытку.".to_string()
        }
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
            "Файл журнала запусков повреждён или не является базой данных SQLite.".to_string()
        }
        _ => fallback.to_string(),
    }
}

pub(super) fn open_db(path: &str) -> Result<Connection, String> {
    let raw = path.trim();
    if raw.is_empty() {
        return Err("Укажите путь к журналу запусков.".to_string());
    }
    let expanded = expand_home(raw);
    if !expanded.exists() {
        return Err("Файл журнала запусков не найден.".to_string());
    }
    let conn = Connection::open_with_flags(
        &expanded,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|err| {
        db_error(
            &err,
            "Не удалось открыть журнал запусков только для чтения.",
        )
    })?;
    conn.busy_timeout(SQLITE_TIMEOUT)
        .map_err(|_| "Не удалось настроить ожидание журнала запусков.".to_string())?;

    let version: Option<String> = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| {
            if err.to_string().contains("no such table") {
                "Файл не является журналом DroidHub или повреждён.".to_string()
            } else {
                db_error(&err, "Не удалось прочитать сведения о журнале запусков.")
            }
        })?;

    match version.as_deref() {
        Some(SCHEMA_VERSION) => Ok(conn),
        Some(_) => Err("Версия журнала запусков не поддерживается.".to_string()),
        None => Err("Журнал запусков не содержит сведений о версии схемы.".to_string()),
    }
}

fn load_page(
    path: &str,
    before: Option<(i64, &str)>,
    scenario: Option<&str>,
) -> Result<(Vec<RunSummary>, bool), String> {
    let mut db = open_db(path)?;
    let conn = db
        .transaction()
        .map_err(|err| db_error(&err, "Журнал недоступен"))?;
    let time = before.map(|v| v.0);
    let id = before.map(|v| v.1);
    let mut runs = {
        let mut statement = conn
            .prepare(
                "SELECT r.run_id, r.scenario, r.status, r.created_at, r.parent_run_id,
                        (SELECT COUNT(*) FROM run_targets WHERE run_id = r.run_id)
                 FROM runs r
                 WHERE (?4 IS NULL OR scenario=?4) AND (?2 IS NULL OR (r.created_at,r.run_id)<(?2,?3))
                 ORDER BY r.created_at DESC, r.run_id DESC
                 LIMIT ?1",
            )
            .map_err(|err| db_error(&err, "Не удалось подготовить чтение журнала запусков."))?;
        let rows = statement
            .query_map(
                rusqlite::params![RECENT_LIMIT + 1, time, id, scenario],
                |row| {
                    Ok(RunSummary {
                        run_id: row.get(0)?,
                        scenario: row.get(1)?,
                        status: row.get(2)?,
                        created_at: row.get(3)?,
                        parent_run_id: row.get(4)?,
                        target_count: row.get::<_, i64>(5)?.max(0) as u32,
                        devices: Vec::new(),
                    })
                },
            )
            .map_err(|err| db_error(&err, "Не удалось прочитать список запусков."))?;
        let mut collected = Vec::new();
        for row in rows {
            collected
                .push(row.map_err(|err| db_error(&err, "Не удалось прочитать список запусков."))?);
        }
        collected
    };

    if !runs.is_empty() {
        let mut index: HashMap<String, usize> = HashMap::new();
        for (position, run) in runs.iter().enumerate() {
            index.insert(run.run_id.clone(), position);
        }
        let mut statement = conn
            .prepare(
                "SELECT t.run_id, t.device_id
                 FROM run_targets t
                 JOIN (
                     SELECT run_id FROM runs
                     WHERE (?4 IS NULL OR scenario=?4) AND (?2 IS NULL OR (created_at,run_id)<(?2,?3))
                     ORDER BY created_at DESC, run_id DESC
                     LIMIT ?1
                 ) recent ON recent.run_id = t.run_id
                 ORDER BY t.run_id, t.ord",
            )
            .map_err(|err| db_error(&err, "Не удалось прочитать устройства запусков."))?;
        let rows = statement
            .query_map(
                rusqlite::params![RECENT_LIMIT + 1, time, id, scenario],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(|err| db_error(&err, "Не удалось прочитать устройства запусков."))?;
        for row in rows {
            let (run_id, device_id) =
                row.map_err(|err| db_error(&err, "Не удалось прочитать устройства запусков."))?;
            if let Some(&position) = index.get(&run_id) {
                runs[position].devices.push(device_id);
            }
        }
    }

    let more = runs.len() > RECENT_LIMIT as usize;
    runs.truncate(RECENT_LIMIT as usize);
    Ok((runs, more))
}

fn bounded_text(value: Option<&str>) -> Option<String> {
    value.map(|text| {
        let cleaned: String = text.chars().filter(|c| !c.is_control()).take(120).collect();
        if cleaned.is_empty() {
            "—".to_string()
        } else {
            cleaned
        }
    })
}

use droidhub_core::reports::{clean_steps, CODES, STEPS};
#[cfg(test)]
fn extract_result(result: Option<&str>) -> TargetInfo {
    extract_target(result, "", "")
}
fn extract_target(result: Option<&str>, serial: &str, status: &str) -> TargetInfo {
    let Some(value) = result
        .and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok())
        .filter(|v| v.is_object())
    else {
        return TargetInfo {
            missing_result: true,
            ..Default::default()
        };
    };
    let retry_allowed = droidhub_core::journal::retry_allowed(&value, serial, status);
    TargetInfo {
        code: bounded_text(value["code"].as_str()),
        step: bounded_text(value["step"].as_str()),
        last_ok_step: bounded_text(value["last_ok_step"].as_str()),
        safe_retry: value["safe_retry"].as_bool().map(|flag| {
            if matches!(status, "failed" | "cancelled") {
                retry_allowed
            } else {
                flag
            }
        }),
        retry_allowed,
        battery: value["battery"]
            .as_u64()
            .filter(|v| *v <= 100)
            .map(|v| v as u8),
        steps: clean_steps(&value["steps"]),
        ..Default::default()
    }
}
fn event_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<EventInfo> {
    Ok(EventInfo {
        cursor: row.get(0)?,
        device_id: row.get(1)?,
        step_id: bounded_text(row.get::<_, Option<String>>(2)?.as_deref()),
        status: row.get(3)?,
        code: bounded_text(row.get::<_, Option<String>>(4)?.as_deref()),
        created_at: row.get(5)?,
    })
}

fn load_detail(path: &str, run_id: &str) -> Result<RunDetail, String> {
    load_detail_page(path, run_id, EventPage::Latest)
}

fn load_detail_page(path: &str, run_id: &str, page: EventPage) -> Result<RunDetail, String> {
    let mut database = open_db(path)?;
    let conn = database
        .transaction()
        .map_err(|e| db_error(&e, "Журнал недоступен"))?;
    let mut detail = conn
        .query_row(
            "SELECT run_id, scenario, status, created_at, parent_run_id
             FROM runs WHERE run_id = ?1",
            [run_id],
            |row| {
                Ok(RunDetail {
                    simulated: false,
                    run_id: row.get(0)?,
                    scenario: row.get(1)?,
                    status: row.get(2)?,
                    created_at: row.get(3)?,
                    parent_run_id: row.get(4)?,
                    targets: Vec::new(),
                    events: Vec::new(),
                    events_first_cursor: None,
                    events_last_cursor: None,
                    has_older_events: false,
                    has_newer_events: false,
                    excluded: None,
                    exclusion_rows: Vec::new(),
                })
            },
        )
        .optional()
        .map_err(|err| db_error(&err, "Не удалось прочитать данные запуска."))?
        .ok_or_else(|| "Выбранный запуск не найден в журнале.".to_string())?;

    {
        let mut statement = conn
            .prepare(
                "SELECT device_id, status, result
                 FROM run_targets WHERE run_id = ?1 ORDER BY ord",
            )
            .map_err(|err| db_error(&err, "Не удалось прочитать цели запуска."))?;
        let rows = statement
            .query_map([run_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(|err| db_error(&err, "Не удалось прочитать цели запуска."))?;
        for row in rows {
            let (device_id, status, result) =
                row.map_err(|err| db_error(&err, "Не удалось прочитать цели запуска."))?;
            let info = extract_target(result.as_deref(), &device_id, &status);
            detail.targets.push(TargetInfo {
                device_id,
                status,
                ..info
            });
        }
    }

    // Older journals can omit the plan table. Never read arbitrary plan fields.
    if conn
        .table_exists(None, "run_execution_plans")
        .unwrap_or(false)
    {
        let scope = conn.query_row(
            "SELECT json_array_length(execution_plan,'$.excluded'),
                    CASE WHEN length(CAST(execution_plan AS BLOB)) <= 4194304
                         THEN json_extract(execution_plan,'$.excluded') END
             FROM run_execution_plans
             WHERE run_id=?1 AND json_extract(execution_plan,'$.route')='usb'
               AND json_type(execution_plan,'$.excluded')='array'",
            [run_id],
            |r| Ok((r.get::<_, usize>(0)?, r.get::<_, Option<String>>(1)?)),
        );
        if let Ok((count, raw)) = scope {
            if count <= 10_000 {
                detail.excluded = Some(count);
                detail.exclusion_rows = raw
                    .as_deref()
                    .and_then(|raw| exclusion_rows(raw, &detail.targets))
                    .filter(|rows| rows.len() == count)
                    .unwrap_or_default();
            }
        }
    }
    let read_error = |err| db_error(&err, "Не удалось прочитать события запуска.");
    if conn.table_exists(None, "run_events").map_err(read_error)? {
        // Paging the event log must not hide a slower phone's latest step.
        if detail.targets.iter().any(|t| t.status == "running") {
            let mut query=conn.prepare(
                "SELECT device_id,step_id,status FROM run_events WHERE cursor IN
                 (SELECT MAX(cursor) FROM run_events WHERE run_id=?1 AND step_id IS NOT NULL GROUP BY device_id)"
            ).map_err(read_error)?;
            let mut latest = HashMap::new();
            let mut rows = query.query([run_id]).map_err(read_error)?;
            while let Some(row) = rows.next().map_err(read_error)? {
                let step: String = row.get(1).map_err(read_error)?;
                let status: String = row.get(2).map_err(read_error)?;
                if STEPS.contains(&step.as_str())
                    && matches!(status.as_str(), "succeeded" | "failed" | "skipped")
                {
                    latest.insert(row.get::<_, String>(0).map_err(read_error)?, (step, status));
                }
            }
            for target in &mut detail.targets {
                if target.status == "running" {
                    target.progress = latest.remove(&target.device_id);
                }
            }
        }
        let (clause, cursor, latest_first) = match page {
            EventPage::Latest => ("", None, true),
            EventPage::Older(n) => ("AND cursor < ?2", Some(n), true),
            EventPage::Newer(n) => ("AND cursor > ?2", Some(n), false),
        };
        let order = if latest_first { "DESC" } else { "ASC" };
        let sql = format!(
            "SELECT cursor,device_id,step_id,status,code,created_at FROM run_events
            WHERE run_id=?1 {clause} ORDER BY cursor {order} LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql).map_err(read_error)?;
        let mut rows = stmt
            .query(rusqlite::params![run_id, cursor, EVENTS_LIMIT + 1])
            .map_err(read_error)?;
        while detail.events.len() < EVENTS_LIMIT as usize {
            let Some(row) = rows.next().map_err(read_error)? else {
                break;
            };
            detail.events.push(event_from_row(row).map_err(read_error)?);
        }
        let more = rows.next().map_err(read_error)?.is_some();
        if latest_first {
            detail.events.reverse();
            detail.has_older_events = more;
            detail.has_newer_events = cursor.is_some();
        } else {
            detail.has_older_events = true;
            detail.has_newer_events = more;
        }
        if let (Some(first), Some(last)) = (detail.events.first(), detail.events.last()) {
            detail.events_first_cursor = Some(first.cursor);
            detail.events_last_cursor = Some(last.cursor);
        }
    }

    if super::catalog::archived(&detail.scenario) {
        use droidhub_core::reports::{CODES, STEPS};
        let keep = |v: &mut Option<String>, list: &[&str]| {
            if v.as_deref().is_some_and(|s| !list.contains(&s)) {
                *v = None;
            }
        };
        for t in &mut detail.targets {
            keep(&mut t.code, CODES);
            keep(&mut t.step, STEPS);
            keep(&mut t.last_ok_step, STEPS);
            t.safe_retry = None;
            t.retry_allowed = false;
            t.progress = None;
        }
        for e in &mut detail.events {
            keep(&mut e.step_id, STEPS);
            keep(&mut e.code, CODES);
        }
    }
    Ok(detail)
}

struct RunList<const N: usize> {
    id: &'static str,
    headings: [&'static str; N],
    widths: [f32; N],
    height: f32,
    enabled: bool,
    reveal: bool,
}

struct ListRow<const N: usize> {
    key: egui::Id,
    cells: [String; N],
    status: Color32,
    note: Option<String>,
}

impl<const N: usize> RunList<N> {
    fn show(
        &self,
        ui: &mut egui::Ui,
        len: usize,
        mut selected: Option<usize>,
        row: impl Fn(usize) -> ListRow<N>,
    ) -> (Option<usize>, bool) {
        use egui::Key::*;
        let height = self.height;
        let row_height = ui.text_style_height(&egui::TextStyle::Body).max(17.) + 10.;
        let stride = row_height + ui.spacing().item_spacing.y;
        let width = (ui.available_width() - 14.).max(1.);
        let (_, header) = ui.allocate_space(egui::vec2(width, row_height));
        let focus = ui.interact(
            header,
            ui.make_persistent_id((self.id, "focus")),
            egui::Sense::focusable_noninteractive(),
        );
        let text = ui.visuals().text_color();
        let muted = crate::chrome::colors().muted;
        ui.painter()
            .rect_filled(header, 6., crate::chrome::colors().control);
        ui.painter().hline(
            header.x_range(),
            header.bottom(),
            egui::Stroke::new(1_f32, crate::chrome::colors().line),
        );
        paint_cells(
            ui,
            header,
            self.headings.map(str::to_owned),
            self.widths,
            muted,
            muted,
            true,
        );
        if len == 0 {
            return (None, false);
        }
        let mut reveal = self.reveal;
        let mut choose = None;
        let mut open = false;
        if focus.has_focus() && self.enabled {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    focus.id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                )
            });
            let key = ui.input_mut(|input| {
                [ArrowUp, ArrowDown, Home, End, PageUp, PageDown, Enter]
                    .into_iter()
                    .find(|key| input.consume_key(egui::Modifiers::NONE, *key))
            });
            let last = len - 1;
            let page = ((height - 20.) / stride).floor().max(1.) as usize;
            if let Some(key) = key {
                let next = match key {
                    Enter => {
                        open = selected.is_some();
                        selected
                    }
                    Home => Some(0),
                    End => Some(last),
                    ArrowUp | PageUp => {
                        Some(selected.unwrap_or(0).saturating_sub(if key == PageUp {
                            page
                        } else {
                            1
                        }))
                    }
                    _ => Some(selected.map_or(0, |i| {
                        (i + if key == PageDown { page } else { 1 }).min(last)
                    })),
                };
                if selected != next {
                    choose = next;
                    selected = next;
                    reveal = true;
                }
            }
        }
        let salt = egui::Id::new(self.id);
        let mut list = egui::ScrollArea::vertical()
            .id_salt(self.id)
            .max_height(height)
            .auto_shrink([false, true]);
        if reveal {
            let offset = egui::scroll_area::State::load(ui.ctx(), ui.make_persistent_id(salt))
                .map_or(0., |s| s.offset.y);
            let top = selected.unwrap_or(0) as f32 * stride;
            list = list.vertical_scroll_offset(
                offset.clamp((top + stride.min(height) - height).clamp(0., top), top),
            );
        }
        list.show_rows(ui, row_height, len, |ui, range| {
            for pos in range {
                let entry = row(pos);
                let (_, rect) = ui.allocate_space(egui::vec2(width, row_height));
                let response = ui.interact(
                    rect,
                    ui.make_persistent_id((self.id, entry.key)),
                    egui::Sense::click() - egui::Sense::focusable_noninteractive(),
                );
                let active = selected == Some(pos);
                if active || response.hovered() {
                    let fill = if active {
                        ui.visuals().selection.bg_fill
                    } else {
                        crate::chrome::colors().hover
                    };
                    ui.painter().rect_filled(rect, 6., fill);
                }
                ui.painter().hline(
                    rect.x_range(),
                    rect.bottom(),
                    egui::Stroke::new(1_f32, crate::chrome::colors().line.gamma_multiply(0.45)),
                );
                let color = text;
                let status = entry.status;
                let mut tooltip = entry.cells.join(" · ");
                if let Some(note) = entry.note {
                    tooltip.push('\n');
                    tooltip.push_str(&note);
                }
                paint_cells(ui, rect, entry.cells, self.widths, color, status, false);
                if response.clicked() && self.enabled {
                    focus.request_focus();
                    choose = Some(pos);
                    open = response.double_clicked() && active;
                }
                response.on_hover_text(tooltip);
            }
        });
        (choose, open)
    }
}

fn paint_cells<const N: usize>(
    ui: &egui::Ui,
    rect: egui::Rect,
    cells: [String; N],
    widths: [f32; N],
    text: Color32,
    status: Color32,
    heading: bool,
) {
    let mut x = rect.left();
    for (col, (value, part)) in cells.into_iter().zip(widths).enumerate() {
        let w = part * rect.width();
        let color = if col == 2 { status } else { text };
        let font = if heading {
            super::chrome::bold(ui, 12.5)
        } else if col == 3 {
            egui::FontId::monospace(12.5)
        } else {
            egui::TextStyle::Body.resolve(ui.style())
        };
        let mut job = egui::text::LayoutJob::simple_singleline(value, font, color);
        job.wrap = egui::text::TextWrapping::truncate_at_width((w - 12.).max(1.));
        let galley = ui.painter().layout_job(job);
        let left = x + 8.;
        ui.painter().galley(
            egui::pos2(left, rect.center().y - galley.size().y / 2.),
            galley,
            color,
        );
        x += w;
    }
}

fn matches_search(run: &RunSummary, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let mut haystack = format!(
        "{} {} {} {} {} {}",
        run.scenario_label(),
        status_title(&run.status),
        run.run_id,
        run.scenario,
        run.status,
        format_time(run.created_at)
    )
    .to_lowercase();
    if let Some(parent) = &run.parent_run_id {
        haystack.push(' ');
        haystack.push_str(&parent.to_lowercase());
    }
    for device in &run.devices {
        haystack.push(' ');
        haystack.push_str(&device.to_lowercase());
    }
    haystack.contains(&query)
}

pub(super) fn scenario_title(id: &str) -> &str {
    match id {
        "readiness" => "Проверка готовности",
        "usb_diagnostics" => "Диагностика USB",
        "phone_diagnostics" => "Диагностика телефона",
        "full_diagnostics" => "Диагностика телефона",
        "package_check" => "Проверка приложения",
        "settings_check" => "Проверка экрана настроек",
        "account_warmup" => "Прогрев аккаунтов",
        "google_warmup" => "Прогрев Google-аккаунта",
        "google_region_check" => "Проверка региона Google",
        "phone_geo_setup" => "Настройка гео телефона",
        "smoke" => "Дымовой тест",
        "diagnostics" => "Сбор диагностики",
        other => other,
    }
}

pub(super) fn step_title(id: &str) -> &str {
    match id {
        "account_lookup" => "Подбор аккаунта",
        "plan_check" => "Проверка плана",
        "env_check" => "Проверка окружения телефона",
        "app_launch" => "Запуск приложения",
        "auth" => "Авторизация",
        "region_check" => "Проверка региона Google",
        "region_appeal" => "Заявка на смену региона",
        "warmup" => "Прогрев аккаунта",
        "network_preflight" => "Страна внешнего IP",
        "env_setup" => "Настройка региона Android",
        "transport" => "Подключение USB",
        "android_version" => "Версия ОС",
        "battery" => "Батарея",
        "check_threshold" => "Порог заряда",
        "frame" => "Снимок экрана",
        "boot" => "Загрузка Android",
        "storage" => "Накопитель",
        "memory" => "Оперативная память",
        "network" => "Сеть",
        "hardware" => "Оборудование",
        "installed_app" => "Наличие приложения",
        "control" => "Подключение перед управлением",
        "settings_screen" => "Состояние экрана",
        "settings_intent" => "Запись команды в журнал",
        "settings_open" => "Открытие настроек",
        "settings_reconciled" => "Сверка открытого окна без повторной команды",
        other => other,
    }
}

fn exclusion_reason(text: &str) -> &str {
    let source = text
        .strip_prefix("Потеряна готовность (")
        .and_then(|v| v.strip_suffix(')'))
        .unwrap_or(text);
    if droidhub_core::journal::known_exclusion(source)
        || matches!(
            source,
            "ADB недоступен."
                | "Подтвердите USB-отладку на телефоне."
                | "Телефон не отвечает через ADB."
                | "ADB не подтвердил USB-подключение."
                | "ADB видит несколько записей для этого телефона."
                | "Подключите телефон по USB."
                | "Телефон отсутствует в списке устройств."
                | "Дождитесь обновления списка USB-устройств."
                | "Не удалось получить список устройств ADB. Обновите список."
                | "ADB не выдал идентификатор USB-сессии. Переподключите телефон."
                | "ADB выдал один идентификатор сессии нескольким устройствам. Обновите список."
                | "Не готов (offline)"
                | "Не готов (unauthorized)"
                | "Не готов (Неизвестно)"
                | "Не готов (Нет связи)"
                | "Не готов (Требуется подтверждение)"
                | "Не готов (Не готов)"
        )
    {
        text
    } else {
        "Причина недоступна"
    }
}

fn exclusion_rows(raw: &str, targets: &[TargetInfo]) -> Option<Vec<(String, String)>> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(raw).ok()?;
    if rows.len() > 10_000 {
        return None;
    }
    let mut seen: std::collections::HashSet<&str> =
        targets.iter().map(|t| t.device_id.as_str()).collect();
    rows.iter()
        .map(|row| {
            if row.as_object()?.len() != 2 {
                return None;
            }
            let id = row.get("device_id")?.as_str()?;
            if !droidhub_core::pilot_usb::local(id) || !seen.insert(id) {
                return None;
            }
            let reason = exclusion_reason(row.get("reason")?.as_str()?);
            Some((id.to_owned(), reason.to_owned()))
        })
        .collect()
}

fn show_exclusions(ui: &mut egui::Ui, detail: &RunDetail) {
    let Some(count) = detail.excluded.filter(|n| *n > 0) else {
        return;
    };
    ui.strong(format!("Исключено до запуска · {count}"));
    if detail.exclusion_rows.len() != count {
        ui.weak("Список исключений недоступен.");
        return;
    }
    let height = ui.text_style_height(&egui::TextStyle::Body) + 6.;
    egui::ScrollArea::vertical()
        .id_salt(("excluded", &detail.run_id))
        .max_height(6. * height)
        .show_rows(ui, height, count, |ui, range| {
            for (id, reason) in &detail.exclusion_rows[range] {
                let text = format!("{id} — {reason}");
                ui.add_sized(
                    [ui.available_width(), height],
                    egui::Label::new(&text).truncate(),
                )
                .on_hover_text(text);
            }
        });
}

fn report_summary(ui: &mut egui::Ui, detail: &RunDetail) {
    show_exclusions(ui, detail);
    let status = outcome(detail);
    let color = status_color(status);
    let heading = match status {
        "partial" => "Частичный итог запуска",
        "succeeded" => "Все цели успешно проверены",
        "failed" => "Сбой проверки на всех целях",
        "cancelled" => "Проверка отменена",
        "queued" => "В очереди на выполнение",
        "running" => "Выполняется сценарий…",
        _ => "Итог проверки",
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(heading)
                .font(super::chrome::bold(ui, 14.))
                .color(color),
        );
        ui.weak("·");
        ui.weak(summary(detail));
    });
}

fn outcome(detail: &RunDetail) -> &'static str {
    if detail.status == "queued" {
        return "queued";
    }
    if detail.status == "running"
        || detail
            .targets
            .iter()
            .any(|t| matches!(t.status.as_str(), "queued" | "running"))
    {
        return "running";
    }
    if detail.targets.is_empty() {
        return "unknown";
    }
    if detail.status == "partial" {
        return "partial";
    }
    for state in ["succeeded", "failed", "cancelled"] {
        if detail.targets.iter().all(|t| t.status == state) {
            return state;
        }
    }
    if detail.targets.iter().any(|t| t.status == "succeeded")
        && detail
            .targets
            .iter()
            .any(|t| matches!(t.status.as_str(), "failed" | "cancelled"))
    {
        return "partial";
    }
    "unknown"
}
fn summary(detail: &RunDetail) -> String {
    let count = |state: &str| detail.targets.iter().filter(|t| t.status == state).count();
    let (ok, failed, cancelled) = (count("succeeded"), count("failed"), count("cancelled"));
    let total = detail.targets.len();
    let title = match outcome(detail) {
        "queued" | "running" => "Ход проверки",
        "partial" => "Частичный итог",
        _ => "Итог проверки",
    };
    format!("{title} · успешно {ok} · сбоев {failed} · отменено {cancelled} · всего {total}")
}

pub(super) fn explanation(code: &str) -> &'static str {
    match code {
"ACCOUNT_NOT_ASSIGNED"=>"Аккаунт не назначен.",
"USB_INPUT_BUSY"=>"Управление телефоном было занято.",
"SINGLE_MODE_MULTIPLE_TARGETS"=>"В одиночном режиме выбрано несколько телефонов.",
"AUTH_FAILED"=>"Авторизация не удалась.",
"APP_NOT_FOUND"=>"Приложение не найдено.",
"POOL_FILE_NOT_FOUND"=>"Файл списка аккаунтов не найден.",
"POOL_EMPTY"=>"Список аккаунтов пуст.",
"WARMUP_DAY_COOLDOWN"=>"Сеанс за этот день уже завершён.",
"WARMUP_REGION_LOCKED"=>"Регион плана зафиксирован.",
"WARMUP_DEVICE_MISMATCH"=>"Телефон не совпал с указанным в плане.",
"AUTH_NOT_CONFIRMED"=>"Вход не подтверждён.",
"AUTH_2FA_REQUIRED"=>"Потребовалось двухфакторное подтверждение.",
"AUTH_CHALLENGE_REQUIRED"=>"Потребовалась дополнительная проверка.",
"AGE_VERIFICATION_REQUIRED"=>"Google/YouTube запросил подтверждение возраста 18+.",
"WARMUP_PLAN_PAUSED"=>"План на паузе.",
"ACCOUNT_MISMATCH"=>"Аккаунт не совпал с указанным в плане.",
        "USB_DISCONNECTED" => "Телефон отключён. Проверьте кабель и питание хаба.",
        "USB_SESSION_CHANGED" => {
            "USB-подключение изменилось. Обновите парк и подтвердите телефон заново."
        }
        "ADB_UNAUTHORIZED" => "Разрешите отладку по USB на разблокированном телефоне.",
        "TIMEOUT" => "Телефон не ответил за отведённое время.",
        "PROBE_FAILED" => "Не удалось получить данные с телефона.",
        "BATTERY_LOW" => "Заряд ниже порога проверки.",
        "INVALID_FRAME" => "Телефон вернул повреждённый или слишком большой кадр.",
        "RUN_INTERRUPTED" => "Процесс завершился до окончания проверки.",
        "BOOT_INCOMPLETE" => "Дождитесь загрузки Android.",
        "BATTERY_UNHEALTHY" => "Android сообщает о проблеме с батареей.",
        "NO_DEFAULT_NETWORK" => "На телефоне нет активной сети.",
        "APP_NOT_INSTALLED" => "Приложение не установлено в основном профиле Android.",
        "INPUT_NOT_SENT" => "Команда не отправлена.",
        "INPUT_BUSY_OR_PENDING" => "Телефон занят или предыдущая команда ожидает сверки.",
        "INPUT_JOURNAL_FAILED" => {
            "Не удалось записать команду в журнал. Проверьте доступ к папке данных."
        }
        "INPUT_OUTCOME_UNKNOWN" => {
            "Телефон не успел подтвердить команду ввода (возможно, зависло приложение или пропала связь). Сверьте экран и разблокируйте USB-ввод ниже."
        }
        "SCREEN_ASLEEP" => "Разблокируйте телефон и оставьте экран включённым.",
        "SETTINGS_VISIBLE" => "Окно настроек Android открыто.",
        "NETWORK_COUNTRY_MISMATCH" => "Страна внешнего IP не совпадает с выбранным регионом.",
        "NETWORK_UNVERIFIED" => "Не удалось проверить внешний IP. Проверьте интернет, VPN/прокси и вкладку «Сеть».",
        "ENV_MISMATCH" => "Проверьте часовой пояс, язык и формат времени на телефоне.",
        "INVALID_REGION" => "Выбранный регион не поддерживается.",
        "CANCELLED" => "Проверка отменена.",
        _ => "Неизвестный код результата.",
    }
}

fn retryable(run: &RunDetail, t: &TargetInfo) -> bool {
    !super::catalog::archived(&run.scenario)
        && matches!(run.status.as_str(), "failed" | "partial" | "cancelled")
        && matches!(t.status.as_str(), "failed" | "cancelled")
        && t.retry_allowed
}

fn phone_title(serial: &str, alias: &str, rows: &[serde_json::Value]) -> String {
    let mut matching = rows.iter().filter(|row| row["serial"] == serial);
    let row = matching.next();
    if matching.next().is_some() || row.is_some_and(|r| r["status"] == "conflict") {
        return serial.to_owned();
    }
    let name = if alias.is_empty() { serial } else { alias };
    match row.and_then(|r| r["model"].as_str()) {
        Some(model) if !model.is_empty() && alias.is_empty() => model.to_owned(),
        Some(model) if !model.is_empty() && model != name => format!("{name} ({model})"),
        _ => name.to_owned(),
    }
}

fn render_target_filters(
    ui: &mut egui::Ui,
    current: &mut TargetFilter,
    total: usize,
    running: usize,
    failed: usize,
    done: usize,
) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.;
        for (value, label, n) in [
            (TargetFilter::All, "Все", total),
            (TargetFilter::Running, "В работе", running),
            (TargetFilter::Failed, "Сбои", failed),
            (TargetFilter::Done, "Готово", done),
        ] {
            let selected = *current == value;
            let text_color = if selected {
                crate::chrome::colors().text
            } else if value == TargetFilter::Failed && n > 0 {
                crate::chrome::colors().error
            } else {
                crate::chrome::colors().muted
            };
            let text = RichText::new(format!("{label}  {n}"))
                .size(12.5)
                .color(text_color);
            if ui
                .add(
                    egui::Button::new(text)
                        .fill(if selected {
                            crate::chrome::colors().control
                        } else {
                            egui::Color32::TRANSPARENT
                        })
                        .stroke(egui::Stroke::NONE)
                        .corner_radius(6),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                *current = value;
            }
        }
    });
}

fn elapsed_label(created_at_ms: i64) -> Option<String> {
    let now_ms = chrono::Utc::now().timestamp_millis();
    if created_at_ms <= 0 || now_ms < created_at_ms {
        return None;
    }
    let secs = ((now_ms - created_at_ms) / 1000) as u64;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        Some(format!("{h:02}:{m:02}:{s:02}"))
    } else {
        Some(format!("{m:02}:{s:02}"))
    }
}

fn expected_step_count(scenario: &str) -> usize {
    match scenario {
        "google_warmup" => 6,
        "google_region_check" => 4,
        "account_warmup" => 5,
        "full_diagnostics" => 8,
        "phone_diagnostics" => 6,
        "readiness" => 4,
        "usb_diagnostics" => 4,
        "phone_geo_setup" => 3,
        "package_check" | "settings_check" => 3,
        _ => 4,
    }
}

fn smart_progress(detail: &RunDetail) -> (f32, String) {
    let total = detail.targets.len();
    let running = detail
        .targets
        .iter()
        .filter(|t| matches!(t.status.as_str(), "queued" | "running"))
        .count();
    let completed = total.saturating_sub(running);
    if total == 1 && running == 1 {
        let target = &detail.targets[0];
        let expected = expected_step_count(&detail.scenario);
        let done_steps = detail
            .events
            .iter()
            .filter(|e| e.step_id.is_some() && matches!(e.status.as_str(), "succeeded" | "skipped"))
            .map(|e| e.step_id.as_deref().unwrap_or_default())
            .collect::<std::collections::BTreeSet<_>>()
            .len();
        let current_step = target
            .progress
            .as_ref()
            .map(|(s, _)| step_title(s))
            .or_else(|| target.step.as_deref().map(step_title));
        let frac = ((done_steps as f32 + 0.35) / expected.max(done_steps + 1) as f32).min(0.95);
        let label = match current_step {
            Some(step) => format!("Этап: {step} · выполнено {done_steps} из {expected}"),
            None if target.status == "queued" => "Ожидает в очереди…".to_owned(),
            None => format!("Выполняется · шагов: {done_steps}/{expected}"),
        };
        return (frac, label);
    }
    let frac = if total == 0 {
        0.0
    } else {
        completed as f32 / total as f32
    };
    (frac, format!("Выполнено {completed} из {total}"))
}

fn render_event_feed(ui: &mut egui::Ui, events: &[EventInfo], run_id: &str) {
    ui.add_space(4.);
    egui::CollapsingHeader::new(
        RichText::new(format!("Лента событий ({})", events.len()))
            .font(super::chrome::bold(ui, 13.))
            .color(crate::chrome::colors().muted),
    )
    .id_salt(("event-feed", run_id))
    .default_open(false)
    .show(ui, |ui| {
        egui::Frame::new()
            .fill(crate::chrome::colors().inset)
            .stroke(egui::Stroke::new(1_f32, crate::chrome::colors().line))
            .corner_radius(8)
            .inner_margin(10)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt(("event-feed-scroll", run_id))
                    .max_height(180.)
                    .show(ui, |ui| {
                        for ev in events.iter().rev().take(30) {
                            let time = chrono::DateTime::from_timestamp_millis(ev.created_at)
                                .map(|utc| {
                                    utc.with_timezone(&chrono::Local)
                                        .format("%H:%M:%S")
                                        .to_string()
                                })
                                .unwrap_or_else(|| "—".into());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(time)
                                        .font(egui::FontId::monospace(11.5))
                                        .color(crate::chrome::colors().muted),
                                );
                                let mark = match ev.status.as_str() {
                                    "succeeded" => "●",
                                    "failed" | "cancelled" => "×",
                                    "running" => "›",
                                    _ => "○",
                                };
                                ui.colored_label(
                                    status_color(&ev.status),
                                    format!("{mark} {}", status_title(&ev.status)),
                                );
                                if let Some(step) = &ev.step_id {
                                    ui.label(step_title(step));
                                }
                                if let Some(code) = &ev.code {
                                    ui.label(
                                        RichText::new(code)
                                            .font(egui::FontId::monospace(11.5))
                                            .color(crate::chrome::colors().muted),
                                    );
                                }
                            });
                        }
                    });
            });
    });
}

fn target_card(
    ui: &mut egui::Ui,
    detail: &RunDetail,
    target: &TargetInfo,
    native: bool,
    elevated: bool,
) -> bool {
    ui.push_id((&detail.run_id, &target.device_id), |ui| {
        let mut frame = super::chrome::surface().fill(if elevated {
            crate::chrome::colors().surface
        } else {
            crate::chrome::colors().canvas
        });
        if target.status == "failed" {
            frame = frame.stroke(egui::Stroke::new(
                1_f32,
                crate::chrome::colors().error.gamma_multiply(0.5),
            ));
        }
        frame
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let clicked = target_header(ui, detail, target, native);
                show_measurements(ui, target);
                clicked
            })
            .inner
    })
    .inner
}

fn target_header(ui: &mut egui::Ui, detail: &RunDetail, t: &TargetInfo, native: bool) -> bool {
    let mut clicked = false;
    ui.horizontal_wrapped(|ui| {
        let title = if t.title.is_empty() {
            &t.device_id
        } else {
            &t.title
        };
        ui.label(RichText::new(title).font(super::chrome::bold(ui, 16.)));
        if title != &t.device_id {
            ui.monospace(&t.device_id);
        }
        if let Some(level) = t.battery {
            ui.weak(format!("Заряд {level}%"));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            super::chrome::status_pill(ui, status_title(&t.status), status_kind(&t.status));
        });
    });
    if retryable(detail, t) {
        if native {
            let name = if t.title.is_empty() {
                &t.device_id
            } else {
                &t.title
            };
            clicked = ui.small_button(format!("Повторить только для {name}"))
                .on_hover_text("Перед повтором потребуется подтверждение USB. Остальные отметки в повтор не попадут.")
                .clicked();
        } else {
            ui.weak("Повтор доступен из основного журнала Rust");
        }
    }
    if let Some(step) = &t.step {
        ui.label(format!("Этап · {}", step_title(step)));
    }
    if matches!(t.status.as_str(), "failed" | "cancelled") {
        if let Some(step) = &t.last_ok_step {
            ui.weak(format!("Последний успешный этап · {}", step_title(step)));
        }
        if t.missing_result {
            ui.weak("Нет сохранённого результата. Проверьте события запуска.");
        }
    }
    if let Some(code) = &t.code {
        ui.horizontal_wrapped(|ui| {
            ui.monospace(code);
            ui.label(explanation(code));
        });
        if code == "INPUT_OUTCOME_UNKNOWN"
            && matches!(
                t.step.as_deref(),
                Some("settings_open" | "settings_reconciled")
            )
        {
            ui.weak("Откройте настройки на телефоне и запустите «Проверка экрана настроек» для сверки. Пока команда не подтверждена, повторной отправки не будет.");
        }
    }
    clicked
}

fn show_target_warmup_actions(
    ui: &mut egui::Ui,
    journal_path: &str,
    detail: &RunDetail,
    target: &TargetInfo,
    rows: &[serde_json::Value],
    native: bool,
) -> Result<(), String> {
    if !native || detail.simulated {
        return Ok(());
    }
    let base_dir = std::path::Path::new(journal_path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));

    if detail.scenario == "google_warmup" && matches!(target.status.as_str(), "queued" | "running")
    {
        if let Some(cp) =
            droidhub_core::google_warmup_store::get_checkpoint(base_dir, &target.device_id)
        {
            let mut resume_err = None;
            egui::Frame::new()
                .fill(crate::chrome::colors().control)
                .stroke(egui::Stroke::new(
                    1.2_f32,
                    crate::chrome::colors().warning.gamma_multiply(0.65),
                ))
                .corner_radius(8)
                .inner_margin(12)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        super::chrome::status_pill(
                            ui,
                            "Ожидание подтверждения на телефоне",
                            super::chrome::StatusKind::Warning,
                        );
                        super::chrome::trailing(ui, |ui| {
                            if !cp.resumed
                                && ui
                                    .add(crate::chrome::primary(
                                        RichText::new("Продолжить")
                                            .font(super::chrome::bold(ui, 13.5)),
                                    ))
                                    .clicked()
                                && !droidhub_core::google_warmup_store::mark_checkpoint_resumed(
                                    base_dir,
                                    &target.device_id,
                                )
                            {
                                resume_err = Some(
                                    "Не удалось отправить сигнал продолжения для чекпоинта."
                                        .to_owned(),
                                );
                            }
                        });
                    });
                    if !cp.message.is_empty() {
                        ui.add_space(4.);
                        ui.label(&cp.message);
                    }
                    if cp.resumed {
                        ui.add_space(4.);
                        ui.weak("Сигнал «Продолжить» отправлен, сценарий возобновляет работу…");
                    }
                });
            if let Some(err) = resume_err {
                return Err(err);
            }
        }
    }

    if target.code.as_deref() == Some("INPUT_OUTCOME_UNKNOWN")
        && !matches!(
            target.step.as_deref(),
            Some("settings_open" | "settings_reconciled")
        )
    {
        let input_dir = base_dir.join("device-input");
        if let Ok(Some(expected)) = droidhub_core::input::pending(&input_dir, &target.device_id) {
            let tid = rows
                .iter()
                .find(|r| r["serial"] == target.device_id && r["status"] == "ready")
                .and_then(|r| r["transport"].as_str());
            let action_label = input_action_title(&expected.1);
            ui.horizontal_wrapped(|ui| {
                if action_label.is_empty() {
                    ui.weak(format!("Ожидается сверка USB-ввода ({}).", expected.1));
                } else {
                    ui.weak(format!(
                        "Ожидается сверка USB-ввода: {action_label} ({}).",
                        expected.1
                    ));
                }
                if ui
                    .add_enabled(
                        tid.is_some(),
                        egui::Button::new("Проверить и разблокировать USB-ввод"),
                    )
                    .clicked()
                {
                    if let Some(tid) = tid {
                        droidhub_core::input::reconcile_usb(
                            &input_dir,
                            &target.device_id,
                            tid,
                            &expected,
                        )?;
                    }
                }
                Ok::<(), String>(())
            })
            .inner?;
            if tid.is_none() {
                ui.weak("Подключите телефон по USB, чтобы выполнить сверку и разблокировать ввод.");
            }
        }
    }
    Ok(())
}

fn input_action_title(action: &str) -> &'static str {
    match action {
        "launch_app" => "запуск приложения",
        "open_url" => "открытие ссылки",
        "input_tap" => "нажатие",
        "input_swipe" => "свайп",
        "input_key" => "кнопка Android",
        "input_text" => "ввод текста",
        "clock_set" => "настройка времени",
        "timezone_set" => "часовой пояс",
        "locale_set" => "язык системы",
        "open_settings" => "открытие настроек",
        "http_proxy" => "настройка прокси",
        "private_dns_off" => "отключение частного DNS",
        _ => "",
    }
}

fn prepare_retry(
    path: &str,
    run: &str,
    serial: &str,
    actions: &mut super::actions::Actions,
    bindings: &serde_json::Value,
) -> Result<(), String> {
    let request = open_db(path).and_then(|db| {
        droidhub_core::journal::retry_request(&db, run, serial)
            .map_err(|_| "Повтор этой цели недоступен. Обновите журнал.".to_owned())
    });
    let mut target = serde_json::json!({});
    if let Some(tid) = bindings.get(serial).and_then(|v| v.as_str()) {
        target[serial] = serde_json::json!(tid);
    }
    actions.prepare_retry(request, &target)
}

fn show_measurements(ui: &mut egui::Ui, target: &TargetInfo) {
    if let Some((step, status)) = &target.progress {
        ui.label(
            RichText::new(format!(
                "Текущий шаг · {} · {}",
                step_title(step),
                status_title(status)
            ))
            .strong(),
        );
    }
    let steps: Vec<_> = target.steps.iter().flatten().collect();
    if steps.is_empty() {
        return;
    }
    ui.add_space(4.);
    egui::Grid::new(("target-steps", &target.device_id))
        .num_columns(2)
        .spacing([18., 6.])
        .min_col_width(180.)
        .show(ui, |ui| {
            for step in steps {
                let status = step["status"].as_str().unwrap_or_default();
                let mark = match status {
                    "succeeded" => "●",
                    "failed" | "cancelled" => "×",
                    "running" => "›",
                    _ => "○",
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.;
                    ui.colored_label(status_color(status), mark);
                    ui.label(
                        RichText::new(step_title(step["id"].as_str().unwrap_or_default())).color(
                            if status == "failed" {
                                crate::chrome::colors().error
                            } else {
                                crate::chrome::colors().muted
                            },
                        ),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    if status != "succeeded" {
                        ui.colored_label(status_color(status), status_title(status));
                    }
                    if let Some(text) = step["summary"].as_str() {
                        ui.label(text);
                    }
                    if let Some(code) = step["code"].as_str() {
                        ui.monospace(code);
                        if target.code.as_deref() != Some(code) {
                            ui.weak(explanation(code));
                        }
                    }
                });
                ui.end_row();
            }
        });
}
fn manual_note(ui: &mut egui::Ui, detail: &RunDetail) {
    if matches!(
        detail.scenario.as_str(),
        "phone_diagnostics" | "full_diagnostics"
    ) {
        ui.weak("Android сообщает о наличии оборудования. Камеру, микрофон, динамики и сенсор нужно проверить вручную.");
    }
}

fn report_identity(ui: &mut egui::Ui, detail: &RunDetail, native: bool) {
    ui.label(format_time(detail.created_at));
    if detail.simulated {
        ui.strong("Демо · без подключения к телефону");
    } else if native {
        ui.weak("USB");
    }
    ui.monospace(format!("ID: {}", detail.run_id));
}

fn draw_snapshot(
    ui: &mut egui::Ui,
    detail: &RunDetail,
    native: bool,
    retry: &mut Option<(String, String)>,
) {
    ui.heading(scenario_title(&detail.scenario));
    ui.horizontal_wrapped(|ui| {
        ui.weak("Снимок отчёта");
        report_identity(ui, detail, native);
    });
    report_summary(ui, detail);
    manual_note(ui, detail);
    for target in &detail.targets {
        if target_card(ui, detail, target, native, true) {
            *retry = Some((detail.run_id.clone(), target.device_id.clone()));
        }
    }
}
impl History {
    pub(super) fn process_snapshot_retry(
        &mut self,
        actions: &mut super::actions::Actions,
        bindings: &serde_json::Value,
        allowed: bool,
    ) -> bool {
        let Some((id, serial)) = self.detached_retry.take() else {
            return false;
        };
        if !allowed {
            return false;
        }
        let path = super::runner::path();
        if let Err(e) = prepare_retry(&path.to_string_lossy(), &id, &serial, actions, bindings) {
            actions.message = e;
            return false;
        }
        true
    }
    pub(super) fn report_window(&mut self, ctx: &egui::Context) {
        let Some(detail) = self.detached.as_ref() else {
            return;
        };
        let native = self.detached_native;
        let mut retry = None;
        let title = format!("Отчёт · {}", scenario_title(&detail.scenario));
        let mut open = true;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("diagnostic-report"),
            egui::ViewportBuilder::default()
                .with_title(&title)
                .with_inner_size([760., 560.])
                .with_min_inner_size([560., 400.]),
            |child, class| {
                if class == egui::ViewportClass::Embedded {
                    egui::Window::new(&title)
                        .open(&mut open)
                        .vscroll(true)
                        .show(child, |ui| draw_snapshot(ui, detail, native, &mut retry));
                } else {
                    if child.input(|i| {
                        i.viewport().close_requested() || i.key_pressed(egui::Key::Escape)
                    }) {
                        open = false;
                    }
                    egui::TopBottomPanel::bottom("report-footer").show(child, |ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Закрыть").clicked() {
                                open = false;
                            }
                        });
                    });
                    egui::CentralPanel::default().show(child, |ui| {
                        egui::ScrollArea::vertical()
                            .show(ui, |ui| draw_snapshot(ui, detail, native, &mut retry));
                    });
                }
            },
        );
        if retry.is_some() && native {
            self.detached_retry = retry;
            open = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if !open {
            self.detached_native = false;
            self.detached = None;
        }
    }
}
fn status_title(status: &str) -> &str {
    match status {
        "succeeded" => "Успешно",
        "failed" => "Сбой",
        "partial" => "Частично",
        "skipped" => "Пропущено",
        "cancelled" => "Отменено",
        "running" => "Выполняется",
        "queued" => "В очереди",
        other => other,
    }
}

fn status_kind(status: &str) -> super::chrome::StatusKind {
    match status {
        "succeeded" => super::chrome::StatusKind::Good,
        "failed" => super::chrome::StatusKind::Error,
        "partial" => super::chrome::StatusKind::Warning,
        "running" => super::chrome::StatusKind::Running,
        _ => super::chrome::StatusKind::Muted,
    }
}

fn status_color(status: &str) -> Color32 {
    match status {
        "succeeded" => crate::chrome::colors().good,
        "failed" => crate::chrome::colors().error,
        "partial" => crate::chrome::colors().warning,
        "cancelled" => crate::chrome::colors().muted,
        "running" => crate::chrome::colors().accent,
        "queued" => crate::chrome::colors().muted,
        _ => crate::chrome::colors().muted,
    }
}

impl RunSummary {
    fn scenario_label(&self) -> String {
        let title = scenario_title(&self.scenario);
        if self
            .parent_run_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
        {
            format!("{title} (повтор)")
        } else {
            title.into()
        }
    }
}
fn device_count(n: u32) -> String {
    let noun = match (n % 100, n % 10) {
        (11..=19, _) => "устройств",
        (_, 1) => "устройство",
        (_, 2..=4) => "устройства",
        _ => "устройств",
    };
    format!("{n} {noun}")
}
fn format_time(epoch_ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(epoch_ms)
        .map(|utc| {
            utc.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| epoch_ms.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn create_fixture(path: &std::path::Path) -> Connection {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO schema_meta(key, value) VALUES('schema_version', '1');
             CREATE TABLE runs (
                 run_id TEXT PRIMARY KEY,
                 scenario TEXT NOT NULL,
                 request_id TEXT NOT NULL UNIQUE,
                 params TEXT NOT NULL,
                 parent_run_id TEXT,
                 status TEXT NOT NULL DEFAULT 'queued',
                 created_at INTEGER NOT NULL
             );
             CREATE TABLE run_targets (
                 run_id TEXT NOT NULL,
                 device_id TEXT NOT NULL,
                 ord INTEGER NOT NULL,
                 status TEXT NOT NULL DEFAULT 'queued',
                 result TEXT,
                 PRIMARY KEY (run_id, device_id)
             );
             CREATE TABLE run_events (
                 cursor INTEGER PRIMARY KEY AUTOINCREMENT,
                 run_id TEXT NOT NULL,
                 device_id TEXT NOT NULL,
                 step_id TEXT,
                 status TEXT NOT NULL,
                 code TEXT,
                 created_at INTEGER NOT NULL
             );",
        )
        .unwrap();
        conn
    }

    #[test]
    fn history_table_follows_filtered_rows_and_opens_by_keyboard() {
        use egui::{Event, Key, PointerButton};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let db = create_fixture(&path);
        for n in 0..105 {
            let status = if n % 2 == 0 { "failed" } else { "succeeded" };
            insert_run(&db, &format!("row-{n:03}"), "readiness", status, n, "{}");
        }
        let mut h = History {
            path: path.to_string_lossy().into_owned(),
            status_filter: Some("failed"),
            ..Default::default()
        };
        h.load();
        h.load_more();
        let ctx = egui::Context::default();
        let draw = |h: &mut History, events: Vec<Event>| {
            let mut opened = false;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900., 540.),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let visible = h.visible_runs();
                    opened |= h.run_table(ui, &visible);
                });
            });
            opened
        };
        let key = |h: &mut History, key| {
            draw(
                h,
                vec![Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }],
            )
        };
        draw(&mut h, vec![]);
        let pos = egui::pos2(455., 52.);
        for pressed in [true, false] {
            draw(
                &mut h,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ],
            );
        }
        assert_eq!(h.selected_run_id.as_deref(), Some("row-104"));
        draw(&mut h, vec![]);
        key(&mut h, Key::ArrowDown);
        assert_eq!(h.selected_run_id.as_deref(), Some("row-102"));
        key(&mut h, Key::End);
        assert_eq!(h.detail.as_ref().unwrap().run_id, "row-000");
        assert!(key(&mut h, Key::Enter));
        key(&mut h, Key::PageUp);
        assert_ne!(h.selected_run_id.as_deref(), Some("row-000"));
        key(&mut h, Key::Home);
        assert_eq!(h.selected_run_id.as_deref(), Some("row-104"));
        h.search = "ГОТОВНОСТИ СБОЙ ROW-002".into();
        assert!(!key(&mut h, Key::Enter));
        assert!(h.detail.is_none());
        key(&mut h, Key::ArrowDown);
        assert_eq!(h.selected_run_id.as_deref(), Some("row-002"));
        assert!(key(&mut h, Key::Enter));
    }

    #[test]
    fn failed_refresh_keeps_only_rows_from_the_same_file_and_recovers_selection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite3");
        let db = create_fixture(&path);
        insert_run(&db, "saved", "readiness", "succeeded", 1000, "{}");
        let mut h = History {
            path: path.to_string_lossy().into_owned(),
            ..Default::default()
        };
        h.load();
        h.select_run("saved");
        h.export_requested = true;
        db.execute_batch("BEGIN EXCLUSIVE").unwrap();
        h.reload();
        assert!(h.stale && h.error.is_some() && h.pending.is_none());
        assert_eq!(h.runs[0].run_id, "saved");
        assert!(!h.export_requested && h.support_run().is_none());
        db.execute_batch("ROLLBACK").unwrap();
        h.reload();
        assert!(!h.stale && h.error.is_none());
        assert_eq!(h.detail.as_ref().unwrap().run_id, "saved");
        h.path = dir
            .path()
            .join("other.sqlite3")
            .to_string_lossy()
            .into_owned();
        h.reload();
        assert!(h.error.is_some() && h.runs.is_empty() && h.detail.is_none());
    }
    #[test]
    fn archive_filters_before_pagination_and_switches_without_reading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let db = create_fixture(&path);
        for n in 0..105 {
            insert_run(
                &db,
                &format!("a-{n:03}"),
                "account_warmup",
                "failed",
                n,
                "{}",
            );
            insert_run(
                &db,
                &format!("g-{n:03}"),
                "google_warmup",
                "failed",
                n + 1000,
                "{}",
            );
        }
        let mut h = History::default();
        for (id, prefix) in [("account_warmup", "a-"), ("google_warmup", "g-")] {
            h.choose_archive(id, "active");
            assert!(!h.loaded && h.runs.is_empty() && h.detail.is_none());
            assert_eq!(h.google_archive(), prefix == "g-");
            h.path = path.to_string_lossy().into_owned();
            h.load();
            assert_eq!(h.runs.len(), 100);
            assert!(h.more);
            h.load_more();
            assert_eq!(h.runs.len(), 105);
            assert!(!h.more);
            assert!(h.runs.iter().all(|r| r.run_id.starts_with(prefix)));
        }
    }
    fn insert_run(
        conn: &Connection,
        run_id: &str,
        scenario: &str,
        status: &str,
        created_at: i64,
        params: &str,
    ) {
        conn.execute(
            "INSERT INTO runs(run_id, scenario, request_id, params, parent_run_id, status, created_at)
             VALUES(?1, ?2, ?3, ?4, NULL, ?5, ?6)",
            rusqlite::params![
                run_id,
                scenario,
                format!("req-{run_id}"),
                params,
                status,
                created_at
            ],
        )
        .unwrap();
    }

    fn insert_event(
        conn: &Connection,
        cursor: i64,
        run_id: &str,
        device_id: &str,
        step_id: Option<&str>,
        status: &str,
        code: Option<&str>,
    ) {
        conn.execute(
            "INSERT INTO run_events(cursor, run_id, device_id, step_id, status, code, created_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![cursor, run_id, device_id, step_id, status, code, cursor],
        )
        .unwrap();
    }

    #[test]
    fn archive_redacts_unknown_fields_and_never_retries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.db");
        let db = create_fixture(&path);
        for id in ["legacy_archive"] {
            insert_run(&db, id, id, "failed", 123, r#"{"login":"private"}"#);
            db.execute("INSERT INTO run_targets VALUES(?1,'USB1',0,'failed',?2)",rusqlite::params![id,r#"{"step":"auth","code":"AUTH_FAILED","last_ok_step":"private","safe_retry":true,"steps":[{"id":"auth","status":"failed","code":"AUTH_FAILED","raw":"private"}]}"#]).unwrap();
            insert_event(
                &db,
                1,
                id,
                "USB1",
                Some("private"),
                "failed",
                Some("private"),
            );
            let d = load_detail(path.to_str().unwrap(), id).unwrap();
            let t = &d.targets[0];
            assert!(!retryable(&d, t));
            assert!(t.safe_retry.is_none());
            assert_eq!(t.code.as_deref(), Some("AUTH_FAILED"));
            assert_eq!(t.steps.as_ref().unwrap().len(), 1);
            assert!(!format!("{d:?}").contains("private"));
            let mut h = History::default();
            h.choose_archive(id, "");
            let ctx = egui::Context::default();
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| assert!(h.demo_archive(ui)));
            });
            assert!(!h.loaded && h.detail.is_none());
        }
        assert!(explanation("AGE_VERIFICATION_REQUIRED").contains("18+"));
    }
    #[test]
    fn current_progress_survives_event_pagination() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("progress.db");
        let conn = create_fixture(&path);
        insert_run(&conn, "current", "full_diagnostics", "running", 123, "{}");
        conn.execute_batch("INSERT INTO run_targets VALUES('current','A',0,'running',NULL),('current','B',1,'running',NULL),('current','C',2,'succeeded',NULL)").unwrap();
        insert_event(&conn, 1, "current", "A", Some("battery"), "succeeded", None);
        for n in 2..108 {
            insert_event(&conn, n, "current", "B", Some("network"), "skipped", None);
        }
        insert_event(
            &conn,
            108,
            "current",
            "B",
            Some("frame"),
            "failed",
            Some("INVALID_FRAME"),
        );
        for page in [EventPage::Latest, EventPage::Older(10)] {
            let d = load_detail_page(path.to_str().unwrap(), "current", page).unwrap();
            assert_eq!(
                d.targets[0].progress,
                Some(("battery".into(), "succeeded".into()))
            );
            assert_eq!(
                d.targets[1].progress,
                Some(("frame".into(), "failed".into()))
            );
            assert!(d.targets[2].progress.is_none());
            assert!(summary(&d).contains("успешно 1"));
        }
    }

    #[test]
    fn returning_to_history_refreshes_and_rechecks_selected_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let db = create_fixture(&path);
        insert_run(&db, "one", "readiness", "running", 100, "{}");
        let mut h = History {
            initialized: true,
            path: path.to_string_lossy().into_owned(),
            ..History::default()
        };
        h.load();
        h.select_run("one");
        assert!(h.has_selection());
        insert_run(&db, "two", "readiness", "queued", 101, "{}");
        h.enter_tab(1);
        assert_eq!(h.runs.len(), 1);
        h.enter_tab(2);
        assert_eq!(h.runs[0].run_id, "two");
        assert_eq!(h.selected_run_id.as_deref(), Some("one"));
        h.export_requested = true;
        db.execute("DELETE FROM runs WHERE run_id='one'", [])
            .unwrap();
        h.enter_tab(2);
        assert!(!h.has_selection() && !h.export_requested);
        h.clear_journal();
        h.enter_tab(2);
        assert!(!h.loaded && h.runs.is_empty());
    }

    #[test]
    fn loads_recent_100_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let conn = create_fixture(&path);
        for i in 0..105 {
            insert_run(
                &conn,
                &format!("run-{i:03}"),
                "readiness",
                "succeeded",
                1_700_000_000_000 + i,
                "{}",
            );
        }
        drop(conn);

        let mut history = History {
            path: path.to_string_lossy().into_owned(),
            ..History::default()
        };
        history.load();

        assert!(history.error.is_none());
        assert_eq!(history.runs.len(), 100);
        assert_eq!(history.runs[0].run_id, "run-104");
        assert_eq!(history.runs[99].run_id, "run-005");
        assert!(history.more);
        history.load_more();
        assert_eq!(history.runs.len(), 105);
        assert_eq!(history.runs[104].run_id, "run-000");
        assert!(!history.more);
    }

    #[test]
    fn cursor_handles_tied_times_and_newer_insert_between_pages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.sqlite3");
        let db = create_fixture(&path);
        for i in 0..200 {
            insert_run(
                &db,
                &format!("id{i:03}"),
                "readiness",
                "succeeded",
                500,
                "{}",
            );
        }
        db.execute(
            "INSERT INTO run_targets VALUES('id011','phone',0,'succeeded',NULL)",
            [],
        )
        .unwrap();
        let mut history = History {
            path: path.to_string_lossy().into_owned(),
            ..Default::default()
        };
        history.load();
        assert!(history.more);
        insert_run(&db, "new", "readiness", "running", 501, "{}");
        history.load_more();
        assert!(!history.more);
        assert_eq!(history.runs.len(), 200);
        for (i, row) in history.runs.iter().rev().enumerate() {
            assert_eq!(row.run_id, format!("id{i:03}"));
        }
        assert!(matches_search(&history.runs[188], "phone"));
    }

    #[test]
    fn embedded_report_reads_only_its_run_and_stops_at_completion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.sqlite3");
        let db = create_fixture(&path);
        insert_run(&db, "other", "readiness", "succeeded", 105, "{}");
        insert_run(&db, "current", "package_check", "running", 101, "{}");
        db.execute(
            "INSERT INTO run_targets VALUES('current','A',0,'running',NULL)",
            [],
        )
        .unwrap();
        let mut report = History::following("current");
        report.path = path.to_string_lossy().into_owned();
        let mut actions = super::super::actions::Actions::default();
        let ctx = egui::Context::default();
        for status in ["running", "succeeded"] {
            db.execute("UPDATE runs SET status=? WHERE run_id='current'", [status])
                .unwrap();
            db.execute(
                "UPDATE run_targets SET status=? WHERE run_id='current'",
                [status],
            )
            .unwrap();
            report.next_refresh = None;
            let until = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                let _ = ctx.run(Default::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        assert!(!report.render_report(
                            ui,
                            &mut actions,
                            &[],
                            |_| String::new(),
                            false
                        ));
                    });
                });
                assert!(report.error.is_none(), "{:?}", report.error);
                if report.detail.as_ref().is_some_and(|d| d.status == status) {
                    break;
                }
                assert!(std::time::Instant::now() < until);
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(report.report_title(), "Проверка приложения");
            assert_eq!(report.detail.as_ref().unwrap().targets[0].status, status);
        }
        report.next_refresh = None;
        report.poll_active(&ctx);
        assert!(report.pending.is_none() && !actions.busy());
    }

    #[test]
    fn poll_updates_selected_run_and_disposes_previous_receiver() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.sqlite3");
        let db = create_fixture(&path);
        insert_run(&db, "old", "readiness", "running", 100, "{}");
        insert_run(&db, "new", "readiness", "running", 101, "{}");
        let mut history = History {
            path: path.to_string_lossy().into_owned(),
            ..Default::default()
        };
        history.load();
        history.select_run("old");
        let ctx = egui::Context::default();
        history.poll_active(&ctx);
        assert!(history.pending.is_some());
        history.select_run("new");
        assert!(history.pending.is_none());
        db.execute("UPDATE runs SET status='failed' WHERE run_id='new'", [])
            .unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            history.poll_active(&ctx);
            if history.detail.as_ref().unwrap().status == "failed" {
                break;
            }
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(history.runs[0].status, "failed");
        assert_eq!(history.detail.as_ref().unwrap().run_id, "new");
        assert!(history.pending.is_none());
    }
    #[test]
    fn detail_extracts_only_safe_fields_and_search_matches_targets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let conn = create_fixture(&path);
        insert_run(
            &conn,
            "run-secret",
            "phone_diagnostics",
            "failed",
            1_700_000_100_000,
            r#"{"password":"SUPER_SECRET_PASSWORD","login":"secret@example.com","route":"usb"}"#,
        );
        insert_run(
            &conn,
            "run-other",
            "readiness",
            "succeeded",
            1_700_000_000_000,
            "{}",
        );
        conn.execute(
            "INSERT INTO run_targets(run_id, device_id, ord, status, result)
             VALUES('run-secret', 'SERIAL123', 0, 'failed', ?1)",
            [r#"{"code":"AUTH_FAIL","step":"login","last_ok_step":"open","safe_retry":true,"raw_secret":"RAW_SECRET_VALUE","battery":88}"#],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO run_targets(run_id, device_id, ord, status, result)
             VALUES('run-other', 'SERIAL999', 0, 'succeeded', NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO run_events(run_id, device_id, step_id, status, code, created_at)
             VALUES('run-secret', 'SERIAL123', 'login', 'failed', 'AUTH_TIMEOUT', 1700000100000)",
            [],
        )
        .unwrap();
        drop(conn);

        let mut history = History {
            path: path.to_string_lossy().into_owned(),
            ..History::default()
        };
        history.load();
        assert!(history.error.is_none());
        assert_eq!(history.runs.len(), 2);

        history.select_run("run-secret");
        assert!(history.error.is_none());
        let detail = history.detail.as_ref().unwrap();
        assert_eq!(detail.run_id, "run-secret");
        assert_eq!(detail.targets.len(), 1);
        let target = &detail.targets[0];
        assert_eq!(target.device_id, "SERIAL123");
        assert_eq!(target.code.as_deref(), Some("AUTH_FAIL"));
        assert_eq!(target.step.as_deref(), Some("login"));
        assert_eq!(target.last_ok_step.as_deref(), Some("open"));
        assert_eq!(target.safe_retry, Some(true));
        assert_eq!(detail.events.len(), 1);
        assert_eq!(detail.events[0].code.as_deref(), Some("AUTH_TIMEOUT"));
        assert_eq!(detail.events[0].step_id.as_deref(), Some("login"));

        let debug = format!("{detail:?}");
        assert!(!debug.contains("SUPER_SECRET_PASSWORD"));
        assert!(!debug.contains("secret@example.com"));
        assert!(!debug.contains("RAW_SECRET_VALUE"));
        assert!(!debug.contains("raw_secret"));
        assert!(!debug.contains("\"code\""));

        let first = &history.runs[0];
        assert!(matches_search(first, "SERIAL123"));
        assert!(matches_search(first, "Диагностика телефона"));
        assert!(matches_search(first, "Сбой"));
        assert!(!matches_search(first, "SERIAL999"));
    }

    #[test]
    fn missing_and_invalid_journals_report_russian_errors_without_creating_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.sqlite3");
        let mut history = History {
            path: missing.to_string_lossy().into_owned(),
            ..History::default()
        };
        history.load();
        assert!(history.error.as_deref().unwrap().contains("не найден"));
        assert!(!missing.exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        let corrupt = dir.path().join("corrupt.sqlite3");
        fs::write(&corrupt, b"not a sqlite database").unwrap();
        let before = fs::read(&corrupt).unwrap();
        history.path = corrupt.to_string_lossy().into_owned();
        history.load();
        assert!(history.error.is_some());
        assert_eq!(fs::read(&corrupt).unwrap(), before);

        let old = dir.path().join("old.sqlite3");
        let conn = create_fixture(&old);
        conn.execute(
            "UPDATE schema_meta SET value='99' WHERE key='schema_version'",
            [],
        )
        .unwrap();
        drop(conn);
        history.path = old.to_string_lossy().into_owned();
        history.load();
        assert_eq!(
            history.error.as_deref(),
            Some("Версия журнала запусков не поддерживается.")
        );
    }

    #[test]
    fn reads_do_not_modify_journal_and_busy_timeout_is_short() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite3");
        let conn = create_fixture(&path);
        insert_run(&conn, "run-1", "readiness", "succeeded", 10, "{}");
        conn.execute(
            "INSERT INTO run_targets(run_id, device_id, ord, status, result)
             VALUES('run-1', 'D1', 0, 'succeeded', NULL)",
            [],
        )
        .unwrap();
        drop(conn);

        let before = fs::read(&path).unwrap();
        let mut history = History {
            path: path.to_string_lossy().into_owned(),
            ..History::default()
        };
        history.load();
        history.select_run("run-1");
        assert!(history.error.is_none());
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        let locker = Connection::open(&path).unwrap();
        locker.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        let started = std::time::Instant::now();
        history.load();
        let elapsed = started.elapsed();
        drop(locker);
        assert!(history
            .error
            .as_deref()
            .is_some_and(|e| e.contains("занят")));
        assert!(
            elapsed < Duration::from_millis(1200),
            "elapsed: {elapsed:?}"
        );
    }

    #[test]
    fn event_pages_cover_235_events_with_cursor_gaps_and_foreign_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.sqlite3");
        let conn = create_fixture(&path);
        insert_run(&conn, "run-a", "readiness", "succeeded", 1000, "{}");
        insert_run(&conn, "run-other", "readiness", "failed", 1001, "{}");
        let mut expected = Vec::new();
        let mut cursor = 10i64;
        for i in 0..235 {
            cursor += if i % 7 == 0 { 5 } else { 2 };
            expected.push(cursor);
            insert_event(
                &conn,
                cursor,
                "run-a",
                "D1",
                Some("battery"),
                "succeeded",
                None,
            );
            if i % 10 == 0 {
                insert_event(
                    &conn,
                    cursor + 1,
                    "run-other",
                    "D2",
                    Some("frame"),
                    "failed",
                    Some("TIMEOUT"),
                );
            }
        }
        insert_event(
            &conn,
            cursor + 100,
            "run-other",
            "D2",
            None,
            "running",
            None,
        );
        drop(conn);

        let mut history = History {
            path: path.to_string_lossy().into_owned(),
            ..History::default()
        };
        history.load();
        assert!(history.error.is_none());
        history.select_run("run-a");
        assert!(history.error.is_none());

        let detail = history.detail.as_ref().unwrap();
        assert_eq!(detail.events.len(), 100);
        assert_eq!(detail.events_first_cursor, Some(expected[135]));
        assert_eq!(detail.events_last_cursor, Some(expected[234]));
        assert!(detail.has_older_events);
        assert!(!detail.has_newer_events);
        let latest_cursors: Vec<i64> = detail.events.iter().map(|event| event.cursor).collect();
        assert_eq!(latest_cursors, expected[135..].to_vec());
        assert!(detail.events.iter().all(|event| event.device_id == "D1"));

        let mut pages = Vec::new();
        loop {
            let detail = history.detail.as_ref().unwrap();
            let cursors: Vec<i64> = detail.events.iter().map(|event| event.cursor).collect();
            pages.push(cursors);
            if !detail.has_older_events {
                break;
            }
            let first = detail.events_first_cursor.unwrap();
            history.load_events_page(EventPage::Older(first));
        }
        assert_eq!(
            pages.iter().map(Vec::len).collect::<Vec<_>>(),
            vec![100, 100, 35]
        );
        let mut all = Vec::new();
        for page in pages.iter().rev() {
            all.extend(page.iter().copied());
        }
        assert_eq!(all, expected);
        assert!(!history.detail.as_ref().unwrap().has_older_events);
        assert!(history.detail.as_ref().unwrap().has_newer_events);

        let mut forward = Vec::new();
        loop {
            let detail = history.detail.as_ref().unwrap();
            forward.extend(detail.events.iter().map(|event| event.cursor));
            if !detail.has_newer_events {
                break;
            }
            let last = detail.events_last_cursor.unwrap();
            history.load_events_page(EventPage::Newer(last));
        }
        assert_eq!(forward, expected);
        assert!(history.detail.as_ref().unwrap().has_older_events);
        assert!(!history.detail.as_ref().unwrap().has_newer_events);

        history.load_events_page(EventPage::Older(expected[135]));
        assert_eq!(
            history.detail.as_ref().unwrap().events_first_cursor,
            Some(expected[35])
        );
        history.load_events_page(EventPage::Latest);
        let detail = history.detail.as_ref().unwrap();
        assert_eq!(detail.events_first_cursor, Some(expected[135]));
        assert_eq!(detail.events_last_cursor, Some(expected[234]));
        assert!(detail.has_older_events);
        assert!(!detail.has_newer_events);
    }

    #[test]
    fn event_page_with_exactly_100_events_has_no_neighbors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.sqlite3");
        let conn = create_fixture(&path);
        insert_run(&conn, "run-100", "readiness", "succeeded", 1000, "{}");
        insert_run(&conn, "run-other", "readiness", "failed", 1001, "{}");
        let mut expected = Vec::new();
        let mut cursor = 20i64;
        for i in 0..100 {
            cursor += if i % 5 == 0 { 4 } else { 3 };
            expected.push(cursor);
            insert_event(
                &conn,
                cursor,
                "run-100",
                "D1",
                Some("battery"),
                "succeeded",
                None,
            );
            if i % 8 == 0 {
                insert_event(
                    &conn,
                    cursor + 1,
                    "run-other",
                    "D2",
                    Some("frame"),
                    "failed",
                    Some("TIMEOUT"),
                );
            }
        }
        insert_event(&conn, cursor + 50, "run-other", "D2", None, "running", None);
        drop(conn);

        let mut history = History {
            path: path.to_string_lossy().into_owned(),
            ..History::default()
        };
        history.load();
        assert!(history.error.is_none());
        history.select_run("run-100");
        assert!(history.error.is_none());
        let detail = history.detail.as_ref().unwrap();
        assert_eq!(detail.events.len(), 100);
        assert_eq!(detail.events_first_cursor, Some(expected[0]));
        assert_eq!(detail.events_last_cursor, Some(expected[99]));
        assert!(!detail.has_older_events);
        assert!(!detail.has_newer_events);
        let cursors: Vec<i64> = detail.events.iter().map(|event| event.cursor).collect();
        assert_eq!(cursors, expected);
        assert!(detail.events.iter().all(|event| event.device_id == "D1"));

        history.load_events_page(EventPage::Latest);
        let detail = history.detail.as_ref().unwrap();
        assert_eq!(detail.events.len(), 100);
        assert!(!detail.has_older_events);
        assert!(!detail.has_newer_events);
    }

    #[test]
    fn smart_progress_tracks_steps_for_single_device_runs() {
        let detail = RunDetail {
            scenario: "google_warmup".into(),
            status: "running".into(),
            targets: vec![TargetInfo {
                device_id: "SER1".into(),
                status: "running".into(),
                progress: Some(("auth".into(), "running".into())),
                ..Default::default()
            }],
            events: vec![
                EventInfo {
                    step_id: Some("account_lookup".into()),
                    status: "succeeded".into(),
                    ..Default::default()
                },
                EventInfo {
                    step_id: Some("env_check".into()),
                    status: "succeeded".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let (frac, label) = smart_progress(&detail);
        assert!(frac > 0.3 && frac < 0.9, "unexpected frac: {frac}");
        assert!(label.contains("Авторизация"), "label: {label}");
        assert!(label.contains("2 из 6"), "label: {label}");
    }

    #[test]
    fn active_run_refreshes_latest_page_and_preserves_older_view() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runs.sqlite3");
        let conn = create_fixture(&path);
        insert_run(&conn, "run-a", "readiness", "running", 1000, "{}");
        let mut expected = Vec::new();
        let mut cursor = 100i64;
        for _ in 0..150 {
            cursor += 3;
            expected.push(cursor);
            insert_event(&conn, cursor, "run-a", "D1", None, "running", None);
        }

        let mut history = History {
            path: path.to_string_lossy().into_owned(),
            ..History::default()
        };
        history.load();
        history.select_run("run-a");
        assert!(history.error.is_none());
        {
            let detail = history.detail.as_ref().unwrap();
            assert_eq!(detail.status, "running");
            assert_eq!(detail.events.len(), 100);
            assert_eq!(detail.events_first_cursor, Some(expected[50]));
            assert_eq!(detail.events_last_cursor, Some(expected[149]));
            assert!(detail.has_older_events);
            assert!(!detail.has_newer_events);
        }

        let new_cursor = expected[149] + 7;
        insert_event(&conn, new_cursor, "run-a", "D1", None, "running", None);
        expected.push(new_cursor);
        let ctx = egui::Context::default();
        history.poll_active(&ctx);
        assert!(history.pending.is_some());
        let until = std::time::Instant::now() + Duration::from_secs(3);
        loop {
            history.poll_active(&ctx);
            if history
                .detail
                .as_ref()
                .is_some_and(|detail| detail.events_last_cursor == Some(new_cursor))
            {
                break;
            }
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        {
            let detail = history.detail.as_ref().unwrap();
            assert_eq!(detail.events.len(), 100);
            assert_eq!(detail.events_first_cursor, Some(expected[51]));
            assert_eq!(detail.events_last_cursor, Some(new_cursor));
            assert!(detail.has_older_events);
            assert!(!detail.has_newer_events);
        }

        history.load_events_page(EventPage::Older(expected[51]));
        let older_snapshot: Vec<i64> = history
            .detail
            .as_ref()
            .unwrap()
            .events
            .iter()
            .map(|event| event.cursor)
            .collect();
        assert_eq!(older_snapshot, expected[..51].to_vec());
        assert!(!history.detail.as_ref().unwrap().has_older_events);
        assert!(history.detail.as_ref().unwrap().has_newer_events);

        let newest_cursor = new_cursor + 11;
        insert_event(&conn, newest_cursor, "run-a", "D1", None, "running", None);
        history.poll_active(&ctx);
        history.poll_active(&ctx);
        assert!(history.pending.is_none());
        let older_after: Vec<i64> = history
            .detail
            .as_ref()
            .unwrap()
            .events
            .iter()
            .map(|event| event.cursor)
            .collect();
        assert_eq!(older_after, older_snapshot);

        history.load_events_page(EventPage::Latest);
        let detail = history.detail.as_ref().unwrap();
        assert_eq!(detail.events.len(), 100);
        assert_eq!(detail.events_first_cursor, Some(expected[52]));
        assert_eq!(detail.events_last_cursor, Some(newest_cursor));
        assert!(detail.has_older_events);
        assert!(!detail.has_newer_events);
    }

    #[test]
    fn legacy_journal_without_run_events_shows_targets_and_empty_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy.sqlite3");
        let conn = create_fixture(&path);
        conn.execute_batch("DROP TABLE run_events;").unwrap();
        insert_run(&conn, "run-old", "readiness", "failed", 500, "{}");
        conn.execute(
            "INSERT INTO run_targets(run_id, device_id, ord, status, result)
             VALUES('run-old', 'SN1', 0, 'failed', ?1)",
            [r#"{"code":"USB_DISCONNECTED"}"#],
        )
        .unwrap();
        drop(conn);

        let mut history = History {
            path: path.to_string_lossy().into_owned(),
            ..History::default()
        };
        history.load();
        assert!(history.error.is_none());
        history.select_run("run-old");
        assert!(history.error.is_none(), "error: {:?}", history.error);
        let detail = history.detail.as_ref().unwrap();
        assert_eq!(detail.targets.len(), 1);
        assert_eq!(detail.targets[0].device_id, "SN1");
        assert_eq!(detail.targets[0].code.as_deref(), Some("USB_DISCONNECTED"));
        assert!(detail.events.is_empty());
        assert_eq!(detail.events_first_cursor, None);
        assert_eq!(detail.events_last_cursor, None);
        assert!(!detail.has_older_events);
        assert!(!detail.has_newer_events);

        history.load_events_page(EventPage::Latest);
        assert!(history.error.is_none());
        assert!(history.detail.as_ref().unwrap().events.is_empty());
    }

    #[test]
    fn changing_path_discards_pending_detail_and_uses_new_journal() {
        let dir = tempfile::tempdir().unwrap();
        let first_path = dir.path().join("first.sqlite3");
        let second_path = dir.path().join("second.sqlite3");
        let first = create_fixture(&first_path);
        insert_run(&first, "same", "readiness", "running", 1000, "{}");
        insert_event(&first, 1, "same", "D1", None, "running", None);
        drop(first);
        let second = create_fixture(&second_path);
        insert_run(&second, "same", "readiness", "succeeded", 2000, "{}");
        insert_event(&second, 9, "same", "D9", None, "succeeded", None);
        drop(second);

        let mut history = History {
            path: first_path.to_string_lossy().into_owned(),
            ..History::default()
        };
        history.load();
        history.select_run("same");
        let ctx = egui::Context::default();
        history.poll_active(&ctx);
        assert!(history.pending.is_some());

        history.path = second_path.to_string_lossy().into_owned();
        history.load();
        assert!(history.pending.is_none());
        assert!(history.error.is_none());
        let detail = history.detail.as_ref().unwrap();
        assert_eq!(detail.status, "succeeded");
        assert_eq!(detail.events.len(), 1);
        assert_eq!(detail.events[0].cursor, 9);
        assert_eq!(detail.events[0].device_id, "D9");
        history.poll_active(&ctx);
        let detail = history.detail.as_ref().unwrap();
        assert_eq!(detail.status, "succeeded");
        assert_eq!(detail.events[0].cursor, 9);
    }

    #[test]
    fn formats_time_in_local_zone() {
        use chrono::TimeZone;
        let local = chrono::Local
            .timestamp_millis_opt(1_700_000_000_000)
            .unwrap();
        assert_eq!(
            format_time(1_700_000_000_000),
            local.format("%Y-%m-%d %H:%M:%S").to_string()
        );
        assert_eq!(format_time(i64::MAX), i64::MAX.to_string());
    }

    #[test]
    fn filter_intersects_search_and_drops_invisible_export() {
        let mut h = History::default();
        for (id, status) in [("a", "failed"), ("b", "succeeded")] {
            h.runs.push(RunSummary {
                run_id: id.into(),
                status: status.into(),
                scenario: "package_check".into(),
                parent_run_id: Some("base".into()),
                ..Default::default()
            });
        }
        h.search = "ПОВТОР".into();
        h.selected_run_id = Some("b".into());
        h.detail = Some(RunDetail::default());
        h.export_requested = true;
        h.status_filter = Some("failed");
        assert_eq!(h.visible_runs(), [0]);
        assert!(!h.has_selection() && !h.export_requested && h.selected_run_id.is_none());
        h.search = "нет такого".into();
        assert!(h.visible_runs().is_empty());
        assert_eq!(device_count(11), "11 устройств");
        assert_eq!(device_count(21), "21 устройство");
        assert_eq!(device_count(24), "24 устройства");
    }
}

#[test]
fn report_redacts_arbitrary_database_strings() {
    let history = History {
        detail: Some(RunDetail {
            run_id: "sensitive".into(),
            status: "failed".into(),
            targets: vec![TargetInfo {
                device_id: "sensitive".into(),
                code: Some("USB_SESSION_CHANGED".into()),
                step: Some("sensitive".into()),
                last_ok_step: Some("battery".into()),
                status: "failed".into(),
                ..Default::default()
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let out = history.support_run().unwrap();
    assert!(!out.to_string().contains("sensitive"));
    assert_eq!(out["targets"][0]["device_label"], "Device 1");
    assert_eq!(out["targets"][0]["result"]["code"], "USB_SESSION_CHANGED");
}

#[test]
fn report_keeps_only_bounded_battery_and_known_steps() {
    let t = extract_result(Some(
        r#"{"battery":87,"steps":[{"id":"battery","status":"failed","code":"BATTERY_LOW","summary":"private"}]}"#,
    ));
    assert_eq!(t.battery, Some(87));
    assert_eq!(
        t.steps.unwrap(),
        vec![serde_json::json!({"id":"battery","status":"failed","code":"BATTERY_LOW"})]
    );
    assert!(extract_result(Some(r#"{"battery":101}"#)).battery.is_none());
    assert!(extract_result(None).missing_result);
    for list in [
        r#"[{"id":"frame","status":"failed","code":"private"}]"#,
        r#"[{"id":"frame","status":"failed"},{"id":"frame","status":"failed"}]"#,
        r#"[{"id":"private","status":"failed"}]"#,
        r#"[{"id":"frame","status":"private"}]"#,
    ] {
        assert!(clean_steps(&serde_json::from_str(list).unwrap()).is_none());
    }
}

#[test]
fn usb_exclusions_are_saved_only_in_the_local_plan() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs.sqlite3");
    let db = droidhub_core::journal::Journal::open(&path).unwrap();
    let mut req = serde_json::json!({"scenario":"readiness","params":{},"bindings":{"A":"1"},"excluded":{"private-phone":"USB отключён"}});
    db.enqueue("id", &req).unwrap();
    let conn = open_db(path.to_str().unwrap()).unwrap();
    let plan: String = conn
        .query_row(
            "SELECT execution_plan FROM run_execution_plans WHERE run_id='id'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&plan).unwrap(),
        serde_json::json!({"route":"usb","excluded":[{"device_id":"private-phone","reason":"USB отключён"}]})
    );
    let detail = load_detail(path.to_str().unwrap(), "id").unwrap();
    assert_eq!(detail.targets.len(), 1);
    assert_eq!(
        detail.exclusion_rows,
        vec![("private-phone".into(), "USB отключён".into())]
    );
    assert_eq!(detail.targets[0].device_id, "A");
    let history = History {
        detail: Some(detail),
        ..History::default()
    };
    let run = history.support_run().unwrap();
    assert_eq!(run["scope"]["excluded_count"], 1);
    assert!(!run.to_string().contains("private-phone"));
    req["excluded"] = serde_json::json!({"A":"Нет связи"});
    assert!(db.enqueue("bad", &req).is_err());
    assert!(load_detail(path.to_str().unwrap(), "bad").is_err());
}

#[test]
fn native_run_scope_and_missing_target_survive_export() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs.sqlite3");
    let journal = droidhub_core::journal::Journal::open(&path).unwrap();
    journal
        .begin(
            "id",
            &serde_json::json!({"scenario":"readiness","params":{},"bindings":{"private":"1"}}),
        )
        .unwrap();
    let history = History {
        detail: Some(load_detail(path.to_str().unwrap(), "id").unwrap()),
        ..Default::default()
    };
    let run = history.support_run().unwrap();
    assert_eq!(
        run["scope"],
        serde_json::json!({"route":"usb","excluded_count":0})
    );
    assert!(run["targets"][0]["result"].is_null());
    assert!(!run.to_string().contains("private"));
}

#[test]
fn active_queue_orders_running_then_waiting_and_reports_cancellation() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("runs.sqlite3");
    assert!(active_runs(&path).unwrap().is_empty());
    assert!(!path.exists());
    let db = droidhub_core::journal::Journal::open(&path).unwrap();
    for id in ["rust-1-1", "rust-3-3", "rust-2-2"] {
        db.enqueue(
            id,
            &serde_json::json!({"scenario":"readiness","params":{},"bindings":{"A":"1","B":"2"}}),
        )
        .unwrap();
    }
    assert!(db.admit("rust-1-1").unwrap());
    db.record("rust-1-1", "A", &serde_json::json!({"status":"succeeded"}))
        .unwrap();
    db.cancel("rust-1-1").unwrap();
    let rows = active_runs(&path).unwrap();
    assert_eq!(
        rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["rust-1-1", "rust-3-3", "rust-2-2"]
    );
    assert_eq!(
        rows[0].phone_names(&|s| if s == "A" {
            "Тест".into()
        } else {
            String::new()
        }),
        "Тест, B"
    );
    assert!(rows[0].cancelling);
    assert_eq!((rows[0].done, rows[0].total), (1, 2));
    let mut queue = Queue::default();
    queue.selected = Some("rust-2-2".into());
    queue.replace(rows.into_iter().rev().collect());
    assert_eq!(queue.selected.as_deref(), Some("rust-2-2"));
    db.cancel("rust-2-2").unwrap();
    queue.replace(active_runs(&path).unwrap());
    assert_eq!(queue.rows.len(), 2);
    assert!(queue.selected.is_none());
}

#[derive(Default)]
struct BackupUi {
    output: String,
    pending: Option<std::sync::mpsc::Receiver<String>>,
    notice: String,
}

impl BackupUi {
    fn show(&mut self, ui: &mut egui::Ui, source: std::path::PathBuf) {
        ui.collapsing("Резервная копия журнала", |ui| {
            ui.label("Копия содержит серийные номера и параметры запусков. Выберите защищённую локальную папку.");
            if let Some(rx) = &self.pending {
                use std::sync::mpsc::TryRecvError;
                self.notice = match rx.try_recv() {
                    Ok(msg) => msg,
                    Err(TryRecvError::Disconnected) => "Копирование прервано".into(),
                    Err(TryRecvError::Empty) => {
                        ui.spinner();
                        ui.label("Копирование и проверка журнала…");
                        return;
                    }
                };
                self.pending = None;
            }
            ui.label(format!("Источник — {}", source.display()));
            if ui.add(egui::TextEdit::singleline(&mut self.output).desired_width(f32::INFINITY).hint_text("Полный путь к новому файлу .sqlite3")).changed() {
                self.notice.clear();
            }
            let out = expand_home(self.output.trim());
            let valid = !source.as_os_str().is_empty() && out.is_absolute() && out.extension().is_some_and(|s| s.eq_ignore_ascii_case("sqlite3"));
            if ui.add_enabled(valid, egui::Button::new("Сохранить копию")).clicked() {
                let (tx, rx) = std::sync::mpsc::channel();
                self.pending = Some(rx);
                self.notice.clear();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    use std::io::ErrorKind;
                    let message = match droidhub_core::backup::snapshot(&source, &out) {
                        Ok(v) => format!("Сохранено в {} · запусков {} · целей {}", out.display(),v["runs_count"],v["run_targets_count"]),
                        Err(e) => match e.kind() {
                            ErrorKind::AlreadyExists => "Файл уже существует. Выберите другое имя.",
                            ErrorKind::NotFound => "Не найден журнал или папка назначения.",
                            ErrorKind::TimedOut => "Журнал занят. Повторите позже.",
                            _ => "Не удалось создать или проверить копию. Проверьте журнал, права и свободное место."
                        }.to_owned(),
                    };
                    let _ = tx.send(message);
                    ctx.request_repaint();
                });
            }
            if !self.notice.is_empty() { ui.label(&self.notice); }
        });
    }
}

#[test]
fn settings_steps_are_visible_without_window_data() {
    for step in STEPS {
        assert_ne!(step_title(step), *step);
    }
    let raw = serde_json::json!([{"id":"transport","status":"succeeded"},{"id":"settings_reconciled","status":"succeeded","code":"SETTINGS_VISIBLE","focus":"private"}]);
    let steps = clean_steps(&raw).unwrap();
    assert_eq!(steps[1]["code"], "SETTINGS_VISIBLE");
    assert!(steps[1].get("focus").is_none());
    assert_eq!(status_title("skipped"), "Пропущено");
}

#[test]
fn detached_report_is_a_fixed_snapshot_and_renders_without_a_display() {
    let detail = RunDetail {
        scenario: "full_diagnostics".into(),
        status: "partial".into(),
        excluded: Some(1),
        exclusion_rows: vec![("PRIVATE".into(), "Нет связи".into())],
        targets: vec![
            TargetInfo {
                device_id: "A".into(),
                status: "succeeded".into(),
                ..extract_result(Some(
                    r#"{"steps":[{"id":"battery","level":42,"status":"succeeded","summary":"PRIVATE"}]}"#,
                ))
            },
            TargetInfo {
                device_id: "B".into(),
                status: "failed".into(),
                ..Default::default()
            },
            TargetInfo {
                device_id: "C".into(),
                status: "cancelled".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    assert_eq!(
        summary(&detail),
        "Частичный итог · успешно 1 · сбоев 1 · отменено 1 · всего 3"
    );
    let mut history = History {
        detached: Some(detail.clone()),
        detail: Some(detail),
        ..Default::default()
    };
    assert!(!history
        .support_run()
        .unwrap()
        .to_string()
        .contains("summary"));
    history.detail = None;
    let ctx = egui::Context::default();
    ctx.set_embed_viewports(true);
    for _ in 0..2 {
        let output = ctx.run(egui::RawInput::default(), |ctx| history.report_window(ctx));
        assert!(!output.shapes.is_empty());
    }
    let snapshot = history.detached.unwrap();
    let steps = snapshot.targets[0].steps.as_ref().unwrap();
    assert_eq!(steps[0]["summary"], "42%");
    assert!(!format!("{steps:?}").contains("PRIVATE"));
}

#[test]
fn report_describes_every_public_error_and_preserves_region_steps() {
    for code in CODES {
        assert_ne!(explanation(code), explanation("unknown"), "{code}");
    }
    for (status, code) in [("failed", "ENV_MISMATCH"), ("cancelled", "CANCELLED")] {
        let v = serde_json::json!([{"id":"env_setup","status":status,"code":code,"raw":"PRIVATE"}]);
        let steps = clean_steps(&v).unwrap();
        assert_eq!(steps[0]["code"], code);
        assert_eq!(steps[0]["status"], status);
        assert!(!format!("{steps:?}").contains("PRIVATE"));
    }
}

#[test]
fn snapshot_retry_rechecks_current_journal_and_never_dispatches() {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("native-runs.sqlite3");
    let file = path.to_str().unwrap();
    let journal = droidhub_core::journal::Journal::open(&path).unwrap();
    let request = json!({"scenario":"readiness","version":"1.0.0","params":{"min_battery":50},"bindings":{"a":"3","b":"4"}});
    journal.begin("base", &request).unwrap();
    journal.record("base","a",&json!({"status":"failed","safe_retry":true,"code":"BATTERY_LOW","step":"check_threshold","last_ok_step":"battery"})).unwrap();
    journal
        .record(
            "base",
            "b",
            &json!({"status":"succeeded","safe_retry":true}),
        )
        .unwrap();
    journal.finish("base").unwrap();
    let snapshot = load_detail(file, "base").unwrap();
    assert_eq!(snapshot.status, "partial");
    assert_eq!(
        snapshot
            .targets
            .iter()
            .filter(|t| retryable(&snapshot, t))
            .count(),
        1
    );
    let mut actions = super::actions::Actions::default();
    let bindings = json!({"a":"3"});
    for wrong in [json!({"a":"5"}), json!({"b":"4"}), json!({"a":"5","b":"4"})] {
        assert!(prepare_retry(file, "base", "a", &mut actions, &wrong).is_err());
    }
    assert!(prepare_retry(file, "base", "b", &mut actions, &bindings).is_err());
    assert!(prepare_retry(file, "base", "a", &mut actions, &bindings).is_ok());
    assert!(prepare_retry(file, "base", "a", &mut actions, &request["bindings"]).is_ok());
    let mut workspace = super::picker::Workspace::default();
    let mut rows = vec![
        json!({"serial":"a","transport":"3","usb":"1","status":"ready"}),
        json!({"serial":"b","transport":"4","usb":"2","status":"ready"}),
    ];
    workspace.reset(&rows, &actions.retry_target());
    assert_eq!(json!(workspace.targets), bindings);
    rows[0]["transport"] = json!("9");
    workspace.recheck(&rows);
    assert!(workspace.targets.is_empty());
    assert!(!actions.busy() && actions.run.is_empty());
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM runs", [], |row| row
            .get::<_, usize>(0))
            .unwrap(),
        1
    );
    db.execute("UPDATE run_targets SET result=? WHERE device_id='a'",[json!({"status":"failed","safe_retry":true,"steps":[{"id":"transport","status":"failed","code":"USB_SESSION_CHANGED"}]}).to_string()]).unwrap();
    assert!(prepare_retry(file, "base", "a", &mut actions, &bindings).is_err());
    let fresh = load_detail(file, "base").unwrap();
    assert!(!fresh.targets.iter().any(|t| retryable(&fresh, t)));
    assert_eq!(fresh.targets[0].safe_retry, Some(false));
    assert!(snapshot.targets.iter().any(|t| retryable(&snapshot, t)));
}

#[test]
fn detached_request_is_consumed_without_io_in_view_only_mode() {
    let mut history = History {
        detached_retry: Some(("base".into(), "phone".into())),
        ..Default::default()
    };
    let mut actions = super::actions::Actions::default();
    assert!(!history.process_snapshot_retry(&mut actions, &serde_json::Value::Null, false));
    assert!(history.detached_retry.is_none());
    assert!(!actions.busy() && actions.message.is_empty());
}

#[test]
fn scheduled_selection_resolves_only_the_matching_attempt() {
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("runs.sqlite3");
    let journal = droidhub_core::journal::Journal::open(&path).unwrap();
    let config = droidhub_core::schedule::parse(
        br#"{"schedules":[{"id":"daily","serial":"PHONE","every_seconds":3600}]}"#,
    )
    .unwrap();
    let job = &config.jobs[0];
    let id = droidhub_core::scheduler::fingerprint(job);
    let req = serde_json::json!({"scenario":job.scenario,"version":job.version,"params":job.params,"bindings":{"PHONE":"7"}});
    journal.enqueue("rust-1-1", &req).unwrap();
    let mut automatic = req.clone();
    automatic["scheduled"] = true.into();
    automatic["cli_key"] = format!("schedule-{:x}", Sha256::digest(format!("{id}:i1:0"))).into();
    journal.enqueue("rust-1-2", &automatic).unwrap();
    let keys = std::slice::from_ref(&id);
    assert!(active_attempts(&path, keys)
        .unwrap()
        .iter()
        .all(|r| r.job.is_none()));
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE native_schedule_state(job TEXT PRIMARY KEY,slot TEXT,attempt INTEGER,expires INTEGER,next INTEGER,status TEXT)").unwrap();
    db.execute(
        "INSERT INTO native_schedule_state VALUES (?,'i1',0,8000,0,'queued')",
        [&id],
    )
    .unwrap();
    let activity = Activity {
        local: Some((id.clone(), job.scenario.clone(), job.serial.clone())),
        cells: Default::default(),
        note: "daily".into(),
    };
    let mut queue = Queue {
        schedule_selection: Some(id.clone()),
        ..Default::default()
    };
    queue.replace(active_attempts(&path, keys).unwrap());
    assert_eq!(
        queue
            .rows
            .iter()
            .filter(|row| row.belongs_to(&activity))
            .count(),
        1
    );
    queue.follow_selection(&[activity]);
    assert_eq!(queue.selected.as_deref(), Some("rust-1-2"));
    assert!(queue.schedule_selection.is_none());
    db.execute("UPDATE native_schedule_state SET attempt=1", [])
        .unwrap();
    assert!(active_attempts(&path, keys)
        .unwrap()
        .iter()
        .all(|r| r.job.is_none()));
    assert_eq!(active_runs(&path).unwrap().len(), 2);
}

#[test]
fn report_names_never_guess_a_model_for_ambiguous_serials() {
    use serde_json::json;
    let row = json!({"serial":"P","model":"Pixel","status":"ready"});
    assert_eq!(
        phone_title("P", "Стол", std::slice::from_ref(&row)),
        "Стол (Pixel)"
    );
    assert_eq!(
        phone_title("P", "Pixel", std::slice::from_ref(&row)),
        "Pixel"
    );
    assert_eq!(phone_title("P", "", std::slice::from_ref(&row)), "Pixel");
    assert_eq!(phone_title("P", "Стол", &[row.clone(), row]), "P");
    assert_eq!(
        phone_title("P", "Стол", &[json!({"serial":"P","status":"conflict"})]),
        "P"
    );
    assert_eq!(phone_title("P", "", &[]), "P");
}

#[test]
fn exclusions_accept_legacy_reasons_without_echoing_unknown_text() {
    let targets = [TargetInfo {
        device_id: "A".into(),
        ..Default::default()
    }];
    let rows = exclusion_rows(r#"[{"device_id":"B","reason":"Не готов (Нет связи)"},{"device_id":"C","reason":"Потеряна готовность (USB отключён)"},{"device_id":"D","reason":"Потеряна готовность (PRIVATE)"}]"#,&targets).unwrap();
    assert_eq!(rows[0].1, "Не готов (Нет связи)");
    assert_eq!(rows[1].1, "Потеряна готовность (USB отключён)");
    assert_eq!(rows[2].1, "Причина недоступна");
    for invalid in [
        r#"[{"device_id":"A","reason":"Нет связи"}]"#,
        r#"[{"device_id":"B","reason":"Нет связи"},{"device_id":"B","reason":"Нет связи"}]"#,
        r#"[{"device_id":"B\nX","reason":"Нет связи"}]"#,
        r#"[{"device_id":"B","reason":42}]"#,
        "{}",
        "broken",
    ] {
        assert!(exclusion_rows(invalid, &targets).is_none());
    }
}

#[test]
fn terminal_banner_waits_for_every_device() {
    let mut detail = RunDetail::default();
    for (state, devices, expected) in [
        ("queued", vec!["queued"], "queued"),
        ("running", vec!["succeeded", "failed"], "running"),
        ("partial", vec!["succeeded", "running"], "running"),
        ("partial", vec!["succeeded", "failed"], "partial"),
        ("failed", vec!["failed", "cancelled"], "unknown"),
        ("failed", vec!["failed"], "failed"),
        ("cancelled", vec!["cancelled"], "cancelled"),
        ("succeeded", vec!["succeeded", "succeeded"], "succeeded"),
        ("succeeded", vec![], "unknown"),
    ] {
        detail.status = state.into();
        detail.targets = devices
            .iter()
            .map(|s| TargetInfo {
                status: s.to_string(),
                ..Default::default()
            })
            .collect();
        assert_eq!(outcome(&detail), expected);
        if expected == "running" {
            assert!(summary(&detail).starts_with("Ход проверки"));
        }
    }
}

#[test]
fn legacy_plans_open_read_only_and_invalid_rows_never_hide_the_report() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script-runs.sqlite3");
    let file = path.to_str().unwrap();
    let journal = droidhub_core::journal::Journal::open(&path).unwrap();
    journal
        .begin(
            "legacy",
            &serde_json::json!({"scenario":"readiness","params":{},"bindings":{"A":"1"}}),
        )
        .unwrap();
    drop(journal);
    let db = Connection::open(&path).unwrap();
    let set_plan = |raw: &str| {
        db.execute(
            "UPDATE run_execution_plans SET execution_plan=? WHERE run_id='legacy'",
            [raw],
        )
        .unwrap();
        let detail = load_detail(file, "legacy").unwrap();
        assert_eq!(detail.targets[0].device_id, "A");
        detail
    };
    let plan = serde_json::json!({"route":"usb","adb_server_instance":"f".repeat(64),"excluded":[
        {"device_id":"B","reason":"Не готов (Требуется подтверждение)"},
        {"device_id":"C","reason":"PRIVATE"}]});
    let valid = set_plan(&plan.to_string());
    assert_eq!(valid.excluded, Some(2));
    assert_eq!(
        valid.exclusion_rows[0].1,
        "Не готов (Требуется подтверждение)"
    );
    assert!(!format!("{valid:?}").contains("PRIVATE"));
    let invalid =
        set_plan(r#"{"route":"usb","excluded":[{"device_id":"A","reason":"Нет связи"}]}"#);
    assert_eq!(invalid.excluded, Some(1));
    assert!(invalid.exclusion_rows.is_empty());
    assert_eq!(set_plan("broken").excluded, None);
    db.execute_batch("DROP TABLE run_execution_plans").unwrap();
    assert!(load_detail(file, "legacy").unwrap().excluded.is_none());
}

#[test]
fn active_table_keyboard_cannot_open_an_unstarted_schedule_as_a_run() {
    use egui::{Event, Key, PointerButton};
    let mut queue = Queue {
        next: Some(std::time::Instant::now() + Duration::from_secs(3600)),
        rows: vec![ActiveRow {
            job: None,
            run: Active {
                id: "rust-1-2".into(),
                scenario: "readiness".into(),
                status: "running".into(),
                total: 1,
                done: 0,
                cancelling: false,
            },
            phones: vec!["A".into()],
            created: 0,
        }],
        ..Default::default()
    };
    let scheduled = [Activity {
        local: Some(("plan".into(), "readiness".into(), "A".into())),
        cells: Default::default(),
        note: "daily".into(),
    }];
    let ctx = egui::Context::default();
    let mut actions = super::actions::Actions::default();
    let mut draw = |queue: &mut Queue, events| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(870., 520.),
            )),
            events,
            ..Default::default()
        };
        let mut opened = None;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if let Some(id) = queue.show(ui, &mut actions, true, |_| String::new(), &scheduled)
                {
                    opened = Some(id);
                }
            });
        });
        opened
    };
    draw(&mut queue, vec![]);
    let pos = egui::pos2(130., 63.);
    for pressed in [true, false] {
        draw(
            &mut queue,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ],
        );
    }
    assert_eq!(queue.selected.as_deref(), Some("rust-1-2"));
    draw(&mut queue, vec![]);
    let key = |key| {
        vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]
    };
    draw(&mut queue, key(Key::ArrowDown));
    assert!(queue.selected.is_none());
    assert_eq!(queue.schedule_selection.as_deref(), Some("plan"));
    assert!(draw(&mut queue, key(Key::Enter)).is_none());
    draw(&mut queue, key(Key::ArrowUp));
    assert_eq!(
        draw(&mut queue, key(Key::Enter)).as_deref(),
        Some("rust-1-2")
    );
}
pub(super) fn can_simulate(req: &serde_json::Value) -> bool {
    let params = &req["params"];
    match req["scenario"].as_str() {
        Some("readiness" | "phone_diagnostics" | "usb_diagnostics") => true,
        Some("full_diagnostics") => params["check_control"] == false,
        Some("package_check") => params["package"]
            .as_str()
            .is_some_and(droidhub_core::usb::valid_package),
        _ => false,
    }
}

// Local fixtures feed the same parsers as live diagnostics. Never fall back to ADB.
fn demo_probe(key: &str) -> Result<Vec<u8>, &'static str> {
    let text = match key {
        "transport" => "",
        "android_version" => "14",
        "boot" => "1",
        "battery" => "level: 85\nhealth: 2\nstatus: 2\ntemperature: 295\n",
        "storage" => "Filesystem 1K-blocks Used Available Use% Mounted on\n/dev/block/dm-5 115245056 42100120 73144936 37% /data\n",
        "memory" => "MemTotal: 7812340 kB\nMemAvailable: 3456789 kB\n",
        "network" => "Active default network: 100\nCurrent Networks:\n NetworkAgentInfo{network{100} nc{Transports: WIFI Capabilities: INTERNET&VALIDATED} lp{DnsAddresses: []}}\nStatus:\n",
        "proxy" => "null",
        "hardware" => "feature:android.hardware.camera\nfeature:android.hardware.wifi\nfeature:android.hardware.touchscreen\n",
        "frame" => return Ok(include_bytes!("../../../brand_mark.png").to_vec()),
        "installed_app" => "package:com.android.settings\n",
        _ => return Err("PROBE_FAILED"),
    };
    Ok(text.as_bytes().to_vec())
}

impl History {
    fn demo_view(&self) -> Option<Self> {
        let detail = self.detail.as_ref().filter(|d| d.simulated)?;
        Some(Self {
            selected_run_id: Some(detail.run_id.clone()),
            detail: Some(detail.clone()),
            ..Default::default()
        })
    }

    pub(super) fn simulate(&mut self, req: &serde_json::Value) -> Option<Self> {
        if !can_simulate(req) {
            return None;
        }
        let Some(bindings) = req["bindings"]
            .as_object()
            .filter(|b| (1..=20).contains(&b.len()))
        else {
            return None;
        };
        let scenario = req["scenario"].as_str().unwrap();
        let mut targets = Vec::new();
        for serial in bindings.keys() {
            let result = match scenario {
                "phone_diagnostics" | "full_diagnostics" => {
                    droidhub_core::phone::run(scenario, serial, &req["params"], demo_probe, || {
                        false
                    })
                }
                _ => droidhub_core::diagnostics::run(
                    scenario,
                    serial,
                    &req["params"],
                    demo_probe,
                    || false,
                ),
            };
            let Some(status) = result["status"].as_str() else {
                return None;
            };
            let mut target = extract_target(Some(&result.to_string()), serial, status);
            target.device_id = serial.clone();
            target.status = status.into();
            target.safe_retry = None;
            target.retry_allowed = false;
            targets.push(target);
        }
        self.demo_sequence += 1;
        let detail = RunDetail {
            simulated: true,
            run_id: format!("demo-{}", self.demo_sequence),
            scenario: scenario.into(),
            status: if targets.iter().all(|t| t.status == "succeeded") {
                "succeeded"
            } else {
                "failed"
            }
            .into(),
            created_at: chrono::Utc::now().timestamp_millis(),
            targets,
            ..Default::default()
        };
        self.demo_log.insert(0, detail.clone());
        self.demo_log.truncate(100);
        self.archive = None;
        self.search.clear();
        self.status_filter = None;
        self.selected_run_id = Some(detail.run_id.clone());
        self.detail = Some(detail);
        self.demo_view()
    }

    pub(super) fn preview_history(&mut self, ui: &mut egui::Ui) -> Option<Self> {
        self.runs = self
            .demo_log
            .iter()
            .map(|d| RunSummary {
                run_id: d.run_id.clone(),
                scenario: d.scenario.clone(),
                status: d.status.clone(),
                created_at: d.created_at,
                devices: d.targets.iter().map(|t| t.device_id.clone()).collect(),
                target_count: d.targets.len() as u32,
                parent_run_id: None,
            })
            .collect();
        self.filters(ui, false);
        let visible = self.visible_runs();
        if self.runs.is_empty() {
            empty_history(ui, true);
            return None;
        }
        let mut open = false;
        super::chrome::surface().show(ui, |ui| {
            if visible.is_empty() {
                ui.weak("Нет совпадений.");
            } else {
                open = self.run_table(ui, &visible);
            }
        });
        ui.add_space(6.);
        ui.horizontal(|ui| {
            ui.weak(
                "Демо · последние 100 запусков в памяти · Enter или двойной клик открывает отчёт",
            );
            super::chrome::trailing(ui, |ui| {
                open |= ui
                    .add_enabled(
                        self.detail.is_some(),
                        super::chrome::primary_if(self.detail.is_some(), "Открыть отчёт"),
                    )
                    .clicked();
            });
        });
        if open {
            return self.demo_view();
        }
        None
    }
}
fn empty_history(ui: &mut egui::Ui, demo: bool) {
    super::chrome::surface().show(ui, |ui| {
        let height = (ui.ctx().screen_rect().height() - 280.).clamp(150., 280.);
        ui.set_width(ui.available_width());
        ui.set_min_height(height);
        ui.add_space((height * 0.34 - 32.).max(12.));
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new("История запусков пуста").font(super::chrome::bold(ui, 16.)),
            );
            ui.add_space(4.);
            ui.weak("Запустите сценарий в разделе «Каталог» — здесь сохранятся отчёты по каждому запуску.");
        });
    });
    ui.add_space(4.);
    ui.weak(if demo {
        "Демо · журнал Desktop не читается. Отчёты доступны до закрытия приложения."
    } else {
        "Enter или двойной клик открывает выбранный отчёт"
    });
}

#[cfg(test)]
mod demo_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn embedded_demo_reopens_without_journal_and_never_labels_external_data() {
        let mut h = History::default();
        let mut view = h
            .simulate(&json!({"scenario":"readiness","params":{},"bindings":{"A":"1"}}))
            .unwrap();
        let rows = [json!({"serial":"A","model":"Pixel 8","status":"ready"})];
        let ctx = egui::Context::default();
        let mut actions = super::super::actions::Actions::default();
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                assert!(!view.render_report(ui, &mut actions, &rows, |_| "Стол".into(), false));
            });
        });
        assert!(view.path.is_empty() && view.pending.is_none() && view.detached.is_none());
        assert_eq!(
            view.detail.as_ref().unwrap().targets[0].title,
            "Стол (Pixel 8)"
        );
        let mut reopened = h.demo_view().unwrap();
        assert_eq!(reopened.selected_run_id, view.selected_run_id);
        reopened.label_targets(false, &rows, |_| "Новое имя".into());
        assert_eq!(
            reopened.detail.unwrap().targets[0].title,
            "Новое имя (Pixel 8)"
        );
        h.detail.as_mut().unwrap().simulated = false;
        assert!(h.demo_view().is_none());
        h.label_targets(false, &rows, |_| panic!("external journal alias lookup"));
        assert!(h.detail.as_ref().unwrap().targets[0].title.is_empty());
        h.label_targets(true, &rows, |_| "Стол".into());
        assert_eq!(h.detail.unwrap().targets[0].title, "Стол (Pixel 8)");
    }

    #[test]
    fn diagnostics_use_real_threshold_and_package_rules_without_usb() {
        let mut h = History::default();
        for (scenario, params, code) in [
            (
                "full_diagnostics",
                json!({"min_battery":85,"check_control":false}),
                None,
            ),
            (
                "full_diagnostics",
                json!({"min_battery":86,"check_control":false}),
                Some("BATTERY_LOW"),
            ),
            ("readiness", json!({"min_battery":90}), Some("BATTERY_LOW")),
            ("phone_diagnostics", json!({}), None),
            ("usb_diagnostics", json!({"check_frame":true}), None),
            (
                "package_check",
                json!({"package":"com.android.settings"}),
                None,
            ),
            (
                "package_check",
                json!({"package":"org.example.missing"}),
                Some("APP_NOT_INSTALLED"),
            ),
        ] {
            let before = h.demo_sequence;
            let view = h
                .simulate(&json!({"scenario":scenario,"params":params,"bindings":{"A001":"1"}}))
                .unwrap();
            assert_eq!(h.demo_sequence, before + 1);
            assert!(h.detached.is_none());
            let d = view.detail.as_ref().unwrap();
            assert_eq!(d.targets[0].code.as_deref(), code, "{scenario} {d:?}");
            assert_eq!(
                d.status,
                if code.is_some() {
                    "failed"
                } else {
                    "succeeded"
                }
            );
            assert!(!h.detached_native && !d.targets[0].retry_allowed && h.path.is_empty());
        }
    }
    #[test]
    fn demo_rejects_input_and_caps_history() {
        let mut h = History::default();
        for scenario in [
            "full_diagnostics",
            "settings_check",
            "phone_geo_setup",
            "package_check",
            "unknown",
        ] {
            h.simulate(
                &json!({"scenario":scenario,"params":{"check_control":true},"bindings":{"a":"1"}}),
            );
        }
        assert!(h.demo_log.is_empty());
        for _ in 0..103 {
            h.simulate(&json!({"scenario":"readiness","params":{},"bindings":{"A001":"1"}}));
        }
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| h.preview_history(ui));
        });
        assert_eq!(h.runs.len(), 100);
        assert_eq!(h.runs[0].run_id, "demo-103");
        assert_eq!(h.runs[99].run_id, "demo-4");
        h.search = "A001".into();
        assert_eq!(h.visible_runs().len(), 100);
        h.status_filter = Some("failed");
        assert!(h.visible_runs().is_empty() && h.detail.is_none());
    }
}
