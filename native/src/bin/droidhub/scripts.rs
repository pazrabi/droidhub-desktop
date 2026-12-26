//! Each script on a phone has its own card. A run can have several targets,
//! but its report and cancellation always belong to the whole run.
use super::{
    catalog::{self, ModeFilter, ScenarioKind},
    chrome, history,
    park_selection::transport,
    schedule_ui, viewer, Park,
};
use eframe::egui::{self, vec2, Color32, RichText};
use std::{collections::BTreeMap, time::Duration};

#[path = "scripts/cards.rs"]
pub(super) mod cards;
#[path = "scripts/demo.rs"]
mod demo;
#[path = "scripts/timeline.rs"]
pub(super) mod timeline;
use cards::Icon;

pub(super) const ACTION_HISTORY: &str = "История действий";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Key {
    Plan(String),
    Run(String),
    Schedule(String),
    Demo(usize),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Target {
    pub key: Key,
    // Empty for anonymous schedule snapshots. Never use a display name as a USB identity.
    pub serial: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Status {
    Running,
    PauseAfter,
    Usb,
    Attention,
    Waiting,
    Queued,
    Paused,
    Cancelling,
    Cancelled,
    Skipped,
    Done,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Running => "Идёт",
            Self::PauseAfter => "Пауза после сеанса",
            Self::Usb => "Нет USB",
            Self::Attention => "Нужна помощь",
            Self::Waiting => "По плану",
            Self::Queued => "В очереди",
            Self::Paused => "На паузе",
            Self::Cancelling => "Отмена…",
            Self::Cancelled => "Отменено",
            Self::Skipped => "Пропущено",
            Self::Done => "Готово",
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::Running | Self::PauseAfter | Self::Cancelling => 0,
            Self::Usb | Self::Attention => 1,
            Self::Queued => 2,
            Self::Waiting => 3,
            Self::Paused => 4,
            Self::Cancelled | Self::Skipped | Self::Done => 5,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Attention,
    Live,
    Pending,
    Finished,
}

impl Filter {
    fn accepts(self, status: Status) -> bool {
        match self {
            Self::All => true,
            Self::Finished => matches!(status, Status::Done | Status::Cancelled | Status::Skipped),
            Self::Attention => matches!(status, Status::Attention | Status::Usb),
            Self::Live => matches!(
                status,
                Status::Running | Status::PauseAfter | Status::Cancelling
            ),
            Self::Pending => matches!(status, Status::Waiting | Status::Queued | Status::Paused),
        }
    }
}

pub(super) enum Progress {
    Count(u32, u32, &'static str),
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Action {
    Open,
    Observe,
    Usb,
    Edit,
    Resume,
    Steps,
    Days,
    Report,
    Start,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Open => "Подробнее",
            Self::Observe => "Наблюдать",
            Self::Usb => "Проверить USB",
            Self::Edit => "Изменить время",
            Self::Resume => "Возобновить",
            Self::Steps => ACTION_HISTORY,
            Self::Days => "По дням",
            Self::Report => "Открыть отчёт",
            Self::Start => "Новый запуск",
        }
    }
}

pub(super) struct Task {
    pub target: Target,
    pub name: String,
    pub title: String,
    pub stage: String,
    pub note: String,
    pub status: Status,
    pub kind: ScenarioKind,
    pub progress: Progress,
    pub primary: Action,
    pub report: Option<String>,
}

impl Task {
    // Number only identical titles on the same phone, before filters and status
    // sorting. A label is for display only. All controls use the full Target.
    fn label_repeats(tasks: &mut [Self]) {
        let mut by_title: BTreeMap<_, Vec<usize>> = BTreeMap::new();
        for (i, task) in tasks.iter().enumerate() {
            if !task.target.serial.is_empty() {
                by_title
                    .entry((&task.target.serial, &task.title))
                    .or_default()
                    .push(i);
            }
        }
        let repeats: Vec<_> = by_title.into_values().filter(|v| v.len() > 1).collect();
        for indices in repeats {
            for (n, index) in indices.into_iter().enumerate() {
                tasks[index].title.push_str(&format!("  #{}", n + 1));
            }
        }
    }

    fn schedule(job: &schedule_ui::Activity) -> Self {
        Self {
            target: Target {
                key: Key::Schedule(job.selection_key().to_owned()),
                serial: job
                    .local
                    .as_ref()
                    .map(|(_, _, s)| s.clone())
                    .unwrap_or_default(),
            },
            name: job.cells[1].clone(),
            title: job.cells[0].clone(),
            stage: job.cells[2].clone(),
            note: job.note.clone(),
            status: if job.cells[2] == "Планировщик остановлен" {
                Status::Paused
            } else {
                Status::Waiting
            },
            kind: ScenarioKind::OneShot,
            progress: Progress::Text(job.cells[3].clone()),
            primary: Action::Open,
            report: None,
        }
    }

    fn searchable(&self, query: &str) -> bool {
        query.is_empty()
            || [
                &self.name[..],
                &self.title,
                &self.stage,
                self.status.label(),
                &self.target.serial,
            ]
            .iter()
            .any(|part| part.to_lowercase().replace('ё', "е").contains(query))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) enum View {
    #[default]
    Normal,
    Compact,
    NoPreview,
}

#[derive(Default)]
pub(super) struct Desk {
    view: View,
    focused_screen: Option<bool>,
    filter: Filter,
    mode: ModeFilter,
    search: Option<String>,
    focus: Option<Target>,
    screens: bool,
    empty: bool,
    demo: demo::Example,
}

impl Desk {
    pub(super) fn overview(&mut self) {
        self.focused_screen = None;
        self.focus = None;
    }

    pub(super) fn open_plan(&mut self, account: String) {
        self.reset_filters();
        self.focused_screen = None;
        self.focus = Some(Target {
            key: Key::Plan(account),
            serial: String::new(),
        });
    }

    fn screens_visible(&self) -> bool {
        if self.focused() {
            self.focused_screen.unwrap_or(self.screens)
        } else {
            self.view != View::NoPreview && self.screens
        }
    }

    fn set_screens(&mut self, enabled: bool) {
        if self.focused() {
            // Viewing one phone must never start captures on the other phones.
            self.focused_screen = Some(enabled);
        } else {
            self.screens = enabled;
        }
    }

    fn view_picker(&mut self, ui: &mut egui::Ui) {
        let button = cards::tool(
            ui,
            Icon::Grid,
            "",
            "Вид карточек",
            self.view != View::Normal,
            false,
        );
        egui::Popup::menu(&button).show(|ui| {
            ui.set_min_width(161.);
            ui.spacing_mut().interact_size.y = 29.;
            for (view, title) in [
                (View::Normal, "Обычные карточки"),
                (View::Compact, "Компактные"),
                (View::NoPreview, "Без миниатюр"),
            ] {
                if ui.selectable_value(&mut self.view, view, title).clicked() {
                    if view == View::NoPreview {
                        self.screens = false;
                    }
                    ui.close();
                }
            }
        });
    }

    fn filter_state(&self) -> (Filter, ModeFilter, View, Option<String>) {
        (self.filter, self.mode, self.view, self.search.clone())
    }

    fn query(&self) -> String {
        self.search
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_lowercase()
            .replace('ё', "е")
    }

    fn reset_filters(&mut self) {
        self.filter = Filter::All;
        self.mode = ModeFilter::All;
        self.search = None;
    }

    fn visible_tasks<'a>(&self, tasks: &'a [Task]) -> Vec<&'a Task> {
        let q = self.query();
        let mut visible: Vec<_> = tasks
            .iter()
            .filter(|t| {
                self.mode.matches(t.kind) && self.filter.accepts(t.status) && t.searchable(&q)
            })
            .collect();
        // Keep the current script next to the ones waiting for that device.
        visible.sort_by_key(|t| (&t.target.serial, t.status.rank()));
        visible
    }
}

impl Desk {
    pub(super) fn focused(&self) -> bool {
        self.focus.is_some()
    }

    fn filters(&mut self, ui: &mut egui::Ui, tasks: &[Task]) {
        let q = self.query();
        let mode = self.mode;
        let filtered = || {
            tasks
                .iter()
                .filter(|t| mode.matches(t.kind) && t.searchable(&q))
        };
        let compact = ui.available_width() < 820.;
        let attention = if filtered().any(|t| t.status == Status::Attention) {
            "Внимание"
        } else {
            "Нет USB"
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            ui.spacing_mut().button_padding = vec2(10., 6.);
            ui.spacing_mut().interact_size.y = 30.;
            for (filter, label) in [
                (
                    Filter::All,
                    if compact {
                        "Все"
                    } else {
                        "Все задания"
                    },
                ),
                (Filter::Attention, attention),
                (Filter::Live, "Идут"),
                (Filter::Pending, "Ждут"),
                (Filter::Finished, "Завершены"),
            ] {
                let count = filtered().filter(|t| filter.accepts(t.status)).count();
                if count == 0 && filter != Filter::All && filter != self.filter {
                    continue;
                }
                let active = self.filter == filter;
                let c = chrome::colors();
                let color = if filter == Filter::Attention && count > 0 {
                    Status::Usb.color(ui)
                } else if active {
                    c.text
                } else {
                    c.muted
                };
                let text = RichText::new(format!("{label}  {count}"))
                    .font(if active {
                        chrome::bold(ui, 13.)
                    } else {
                        egui::FontId::proportional(13.)
                    })
                    .color(color);
                let button = egui::Button::new(text)
                    .corner_radius(7)
                    .stroke(egui::Stroke::NONE)
                    .fill(if active {
                        c.selected
                    } else {
                        Color32::TRANSPARENT
                    });
                if ui
                    .add(button)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.filter = filter;
                }
            }
            chrome::trailing(ui, |ui| {
                ModeFilter::picker(ui, &mut self.mode);
                self.view_picker(ui);
            });
        });
        if let Some(q) = &mut self.search {
            ui.add_space(5.);
            let mut close = false;
            ui.horizontal(|ui| {
                let r = ui.add(
                    egui::TextEdit::singleline(q)
                        .hint_text("Телефон, скрипт или состояние")
                        .margin(egui::Margin::symmetric(10, 7))
                        .desired_width((ui.available_width() - 100.).min(420.)),
                );
                if ui
                    .data_mut(|d| d.remove_temp::<bool>(egui::Id::new("desk-find")))
                    .is_some()
                {
                    r.request_focus();
                }
                close = cards::tool(ui, Icon::Close, "", "Закрыть поиск", false, false).clicked()
                    || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)));
            });
            if close {
                self.search = None;
            }
        }
        ui.add_space(if ui.ctx().screen_rect().height() < 630. {
            5.
        } else {
            10.
        });
    }
}

impl Park {
    fn new_script(&mut self) {
        self.scripts_catalog_filter = ModeFilter::All;
        self.catalog_search.clear();
        self.scripts_tab = 1;
    }

    fn back_destination(&self) -> (usize, &'static str) {
        match (self.scripts_tab, self.actions.report.as_deref()) {
            (3, Some(report)) if report.return_tab == 2 => (2, "История"),
            (3, Some(_)) if self.desk.focused() => (0, "Сеанс"),
            (3, None) => (if self.desk.empty { 0 } else { 1 }, "Каталог"),
            _ => (0, "Пульт"),
        }
    }

    fn scripts_back(&mut self) {
        let (tab, _) = self.back_destination();
        if self.scripts_tab == 3 && self.actions.report.is_some() {
            self.actions.message.clear();
        }
        if self.scripts_tab != 3 || self.actions.report.is_none() || tab != 0 {
            self.desk.overview();
        }
        self.scripts_tab = tab;
        self.warmup_plans.leave();
    }

    pub(super) fn scripts_header(&mut self, ui: &mut egui::Ui) {
        let narrow = ui.available_width() < 820.;
        let no_dialog = !egui::Popup::is_any_open(ui.ctx())
            && ui.memory(|m| m.top_modal_layer().is_none())
            && !self.settings.help
            && !self.settings.lab_open()
            && self.wizard.is_none()
            && self.picker.is_none()
            && !self.passport;
        if no_dialog
            && !ui.ctx().wants_keyboard_input()
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            if self.scripts_tab != 0 || self.desk.focused() {
                self.scripts_back();
            } else {
                self.desk.reset_filters();
            }
        }
        let home = self.scripts_tab == 0 && !self.desk.focused();
        let first = home && self.desk.empty;
        chrome::toolbar(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            let (back_tab, back_label) = self.back_destination();
            if !home
                && cards::tool(
                    ui,
                    Icon::Back,
                    if narrow { "" } else { back_label },
                    back_label,
                    false,
                    false,
                )
                .clicked()
            {
                self.scripts_back();
            }
            let title = match self.scripts_tab {
                0 if self.desk.focused() => "Сеанс",
                1 => "Новый запуск",
                2 => "История запусков",
                3 if self.actions.report.is_some() => "Отчёт",
                3 => "Настройка",
                4 => "Демо",
                _ => "Скрипты",
            };
            ui.label(RichText::new(title).font(chrome::bold(ui, if narrow { 20. } else { 23. })));
            if self.demo && self.scripts_tab != 4 {
                ui.label(
                    RichText::new("Демо")
                        .size(12.)
                        .color(Status::Waiting.color(ui)),
                );
            }
            chrome::trailing(ui, |ui| {
                if !first
                    && (matches!(self.scripts_tab, 0 | 2 | 4)
                        || (self.scripts_tab == 3 && self.actions.report.is_some()))
                    && cards::tool(
                        ui,
                        Icon::Plus,
                        "Новый запуск",
                        "Выбрать скрипт",
                        false,
                        true,
                    )
                    .clicked()
                {
                    self.new_script();
                }
                if self.scripts_tab != 2
                    && back_tab != 2
                    && cards::tool(
                        ui,
                        Icon::History,
                        if narrow && !home {
                            ""
                        } else {
                            "История"
                        },
                        "История запусков и отчёты",
                        false,
                        false,
                    )
                    .clicked()
                {
                    self.scripts_tab = 2;
                }
                if self.scripts_tab != 3 {
                    let workspace = self
                        .actions
                        .report
                        .as_ref()
                        .map(|r| r.report_title())
                        .or_else(|| self.actions.workspace_title());
                    if let Some(name) = workspace {
                        let label = if self.actions.report.is_some() {
                            "Отчёт"
                        } else {
                            "Настройка"
                        };
                        if cards::tool(
                            ui,
                            Icon::Stack,
                            if narrow { "" } else { label },
                            &format!("{label} · {name}"),
                            false,
                            false,
                        )
                        .clicked()
                        {
                            self.scripts_tab = 3;
                        }
                    }
                }
                if self.demo
                    && self.scripts_tab != 4
                    && self.samples.title().is_some()
                    && ui.button("Симуляция").clicked()
                {
                    self.scripts_tab = 4;
                }
                if self.scripts_tab == 0 && !first {
                    if !self.demo && (!home || self.desk.view != View::NoPreview) {
                        let on = self.desk.screens_visible();
                        let hint = if !home {
                            if on {
                                "Скрыть экран этого телефона"
                            } else {
                                "Показать экран этого телефона по USB"
                            }
                        } else if on {
                            "Скрыть экраны телефонов"
                        } else {
                            "Показывать живые экраны по USB · только просмотр"
                        };
                        if cards::tool(
                            ui,
                            if on { Icon::Eye } else { Icon::Hide },
                            if home {
                                "Экраны"
                            } else if narrow {
                                ""
                            } else {
                                "Экран"
                            },
                            hint,
                            on,
                            false,
                        )
                        .clicked()
                        {
                            self.desk.set_screens(!on);
                        }
                    }
                    if home {
                        let shortcut = no_dialog
                            && self.settings.preferences.shortcuts()
                            && ui.input_mut(|i| {
                                i.consume_key(egui::Modifiers::COMMAND, egui::Key::K)
                            });
                        if cards::tool(
                            ui,
                            Icon::Search,
                            "",
                            "Найти задание · Ctrl/⌘ K",
                            self.desk.search.is_some(),
                            false,
                        )
                        .clicked()
                            || shortcut
                        {
                            if self.desk.search.is_none() || shortcut {
                                self.desk.search.get_or_insert_with(String::new);
                                ui.data_mut(|d| d.insert_temp(egui::Id::new("desk-find"), true));
                            } else {
                                self.desk.search = None;
                            }
                        }
                        if cards::tool(
                            ui,
                            Icon::Refresh,
                            "",
                            if self.demo {
                                "Вернуть исходный пример"
                            } else {
                                "Обновить задания и USB"
                            },
                            false,
                            false,
                        )
                        .clicked()
                        {
                            if self.demo {
                                self.desk = Desk::default();
                            } else if self.snapshot.is_none() && self.pilot_end.is_none() {
                                self.refresh(ui.ctx());
                                self.warmup_plans.refresh();
                                self.history.enter_tab(0);
                            }
                        }
                    }
                }
            });
        });
    }

    pub(super) fn scripts_catalog(&mut self, ui: &mut egui::Ui, entering: bool, first: bool) {
        if self.settings.preferences.shortcuts()
            && !egui::Popup::is_any_open(ui.ctx())
            && ui.memory(|m| m.top_modal_layer().is_none())
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K))
        {
            let id = ui.id().with("find-script");
            ui.memory_mut(|m| m.request_focus(id));
        }
        if first {
            ui.label(RichText::new("Что запустить?").font(chrome::bold(ui, 17.)));
            ui.add_space(6.);
        }
        let existing = self.actions.workspace_title().is_some();
        let Some(card) = self.actions.catalog(
            ui,
            entering,
            self.demo,
            &mut self.scripts_catalog_filter,
            &mut self.catalog_search,
        ) else {
            return;
        };
        if let catalog::Card::Archive(id) = card {
            if self.demo {
                self.samples.select(id);
                self.scripts_tab = 4;
            } else {
                self.history.choose_archive(id, &self.actions.run);
                self.scripts_tab = 2;
            }
            return;
        }
        if !std::mem::take(&mut self.phone_launch_pending) && !existing {
            self.marks
                .launch(&mut self.workspace, &self.rows, &self.selected);
        }
        self.scripts_tab = 3;
    }

    pub(super) fn scripts_control_center(&mut self, ui: &mut egui::Ui, allowed: bool) {
        if !self.desk.focused() {
            self.history.leave_monitor();
        }
        if !allowed && !self.demo {
            self.desk.empty = true;
            ui.weak("Скрипты доступны в режиме USB и в деморежиме.");
            return;
        }
        let mut loading = false;
        let mut tasks = if self.demo {
            if self.samples.links(ui, true) {
                self.scripts_tab = 4;
                return;
            }
            self.desk.demo.tasks()
        } else {
            let org = self.organizer.as_ref();
            let alias = |serial: &str| org.map(|o| o.alias(serial)).unwrap_or_default();
            let mut plans = self
                .warmup_plans
                .poll_and_summaries(ui.ctx(), &self.rows, &alias);
            let (mut runs, schedules, err, initial) = self.history.poll_active_summaries(
                ui,
                allowed,
                &alias,
                &self.schedule,
                &self.warmup_plans,
                &mut self.desk.focus,
            );
            for msg in self
                .warmup_plans
                .panel_errors()
                .into_iter()
                .chain(err.as_deref())
            {
                ui.colored_label(chrome::colors().error, msg);
            }
            loading = initial;
            plans.append(&mut runs);
            plans.extend(schedules.iter().map(Task::schedule));
            // Resolve aliases for offline phones too, without merging phones with identical names.
            if let Some(org) = org {
                let mut missing = Vec::new();
                let mut seen: std::collections::BTreeSet<&str> = self
                    .rows
                    .iter()
                    .filter_map(|row| row["serial"].as_str())
                    .collect();
                for t in &plans {
                    if !t.target.serial.is_empty() && seen.insert(&t.target.serial) {
                        missing.push(serde_json::json!({"serial":t.target.serial}));
                    }
                }
                let names = org.phone_names(self.rows.iter().chain(&missing));
                for task in &mut plans {
                    if let Some(name) = names.get(&task.target.serial) {
                        task.name.clone_from(name);
                    }
                }
            }
            plans
        };
        Task::label_repeats(&mut tasks);
        self.desk.empty = tasks.is_empty() && !loading;
        if self.desk.empty {
            self.desk.screens = false;
            self.desk.focused_screen = None;
        }
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt(("desk-body", &self.desk.focus, self.desk.empty))
            .auto_shrink([false, true]);
        if !self.desk.focused() && !tasks.is_empty() {
            let previous = self.desk.filter_state();
            self.desk.filters(ui, &tasks);
            if previous != self.desk.filter_state() {
                scroll = scroll.vertical_scroll_offset(0.);
            }
        }
        scroll.show(ui, |ui| self.desk_body(ui, allowed, &tasks, loading));
    }

    fn desk_body(&mut self, ui: &mut egui::Ui, allowed: bool, tasks: &[Task], loading: bool) {
        let fresh = allowed
            && self.error.is_none()
            && self
                .updated
                .is_some_and(|t| t.elapsed() < Duration::from_secs(5));
        let mut frames = cards::Frames {
            sources: &self.thumbnails,
            candidates: viewer::Candidates::default(),
            rows: if fresh { &self.rows } else { &[] },
            enabled: !self.demo && fresh && self.desk.screens_visible(),
            demo: self.demo,
        };
        let mut choice = None;
        let mut plan_action = None;
        let mut refresh = false;
        let mut back = false;
        if let Some(target) = self.desk.focus.clone() {
            let focused = tasks.iter().find(|t| {
                t.target.key == target.key
                    && (target.serial.is_empty() || t.target.serial == target.serial)
            });
            if let Some(t) = focused {
                if target.serial.is_empty() && !t.target.serial.is_empty() {
                    self.desk.focus = Some(t.target.clone());
                }
                let org = self.organizer.as_ref();
                let alias = |serial: &str| org.map(|o| o.alias(serial)).unwrap_or_default();
                let busy = !fresh || self.actions.busy() || self.warmup_auto_pending.is_some();
                let screens = self.desk.screens_visible();
                let mut enable = false;
                cards::inspector(ui, t, &mut frames, screens, &mut enable, |ui| {
                    if t.status == Status::Queued && !t.target.serial.is_empty() {
                        if let Some(worker) = tasks.iter().find(|other| {
                            other.target.serial == t.target.serial
                                && Filter::Live.accepts(other.status)
                        }) {
                            ui.horizontal_wrapped(|ui| {
                                ui.weak("Сейчас на телефоне");
                                if ui.link(&worker.title).clicked() {
                                    choice = Some((worker, Action::Observe));
                                }
                            });
                            ui.add_space(5.);
                        }
                    }
                    match &target.key {
                        Key::Plan(id) => {
                            if t.status == Status::Usb {
                                refresh = usb_help(ui);
                            }
                            plan_action = self
                                .warmup_plans
                                .show_plan_inspector(ui, id, busy, &self.rows, &t.name);
                        }
                        Key::Run(_) => self.history.show_run_inspector(
                            ui,
                            &target,
                            &mut self.actions,
                            &self.rows,
                            &alias,
                            &mut self.scripts_tab,
                        ),
                        Key::Schedule(_) => {
                            ui.label(&t.note);
                        }
                        Key::Demo(index) => self.desk.demo.detail(ui, *index),
                    }
                });
                if enable {
                    self.desk.set_screens(true);
                }
            } else if loading {
                ui.spinner();
            } else {
                ui.label("Задание больше не активно.");
                if let Key::Run(id) = &target.key {
                    if ui.add(chrome::primary("Открыть отчёт")).clicked() {
                        self.actions.open_report(history::History::following(id));
                        self.scripts_tab = 3;
                        back = true;
                    }
                }
                if ui.button("К скриптам").clicked() {
                    back = true;
                }
                if ui.button("История запусков").clicked() {
                    self.scripts_tab = 2;
                    back = true;
                }
            }
        } else if tasks.is_empty() {
            if loading {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("Проверяем очередь…");
                });
            } else {
                self.thumbnails = Default::default();
                self.scripts_catalog(ui, false, true);
                if allowed {
                    ui.add_space(10.);
                    self.schedule.show(ui);
                }
                return;
            }
        } else {
            let visible = self.desk.visible_tasks(tasks);
            if visible.is_empty() {
                ui.add_space(14.);
                ui.label("Подходящих заданий нет.");
                if ui.button("Показать все задания").clicked() {
                    self.desk.reset_filters();
                }
            } else {
                choice = cards::grid(ui, &visible, &mut frames, self.desk.view);
            }
        }
        let candidates = frames.candidates;
        if !self.demo && fresh && self.desk.screens_visible() {
            self.thumbnails
                .update(ui.ctx(), candidates, |s, t| self.screens.active(s, t));
        } else {
            self.thumbnails = Default::default();
        }
        if let Some((t, action)) = choice {
            self.desk_action(ui, t, action, fresh);
        }
        if let Some(action) = plan_action {
            self.dispatch_plan_action(ui, action);
        }
        if refresh {
            self.refresh(ui.ctx());
        }
        if back {
            self.desk.overview();
        }
        if allowed
            && self
                .desk
                .focus
                .as_ref()
                .is_none_or(|t| matches!(t.key, Key::Schedule(_)))
        {
            ui.add_space(10.);
            self.schedule.show(ui);
        }
    }

    fn desk_action(&mut self, ui: &mut egui::Ui, t: &Task, action: Action, fresh: bool) {
        if action == Action::Report {
            if let Some(id) = &t.report {
                self.actions.open_report(history::History::following(id));
                self.scripts_tab = 3;
            }
            return;
        }
        if action == Action::Start {
            if let Some(tid) =
                transport(&self.rows, &t.target.serial).filter(|_| fresh && !self.demo)
            {
                self.actions.invalidate_plan();
                self.workspace.reset(
                    &self.rows,
                    &BTreeMap::from([(t.target.serial.clone(), tid.to_owned())]),
                );
                self.phone_launch_pending = true;
                self.new_script();
            }
            return;
        }
        if let Key::Plan(id) = &t.target.key {
            self.warmup_plans.open_from_desk(id, action);
            if action == Action::Resume {
                return;
            }
            if action == Action::Usb {
                self.refresh(ui.ctx());
            }
        }
        self.desk.focused_screen = None;
        self.desk.focus = Some(t.target.clone());
        ui.ctx().request_repaint();
    }
}

fn usb_help(ui: &mut egui::Ui) -> bool {
    ui.weak("Разблокируйте телефон и разрешите отладку на этом компьютере.");
    let retry = ui.button("Повторить проверку USB").clicked();
    ui.add_space(6.);
    retry
}

#[cfg(test)]
#[path = "scripts/tests.rs"]
mod tests;
