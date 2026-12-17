#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
#[path = "droidhub/actions.rs"]
mod actions;
#[path = "droidhub/background.rs"]
mod background;
#[path = "droidhub/bindings.rs"]
mod bindings;
#[path = "droidhub/browser_route.rs"]
mod browser_route;
#[path = "droidhub/card.rs"]
mod card;
#[path = "droidhub/catalog.rs"]
mod catalog;
#[path = "droidhub/chrome.rs"]
mod chrome;
#[path = "droidhub/connectivity.rs"]
mod connectivity;
#[path = "droidhub/health.rs"]
mod health;
#[path = "droidhub/history.rs"]
mod history;
#[path = "droidhub/hotplug_ui.rs"]
mod hotplug_ui;
#[path = "droidhub/hub.rs"]
mod hub;
#[path = "droidhub/live.rs"]
mod live;
#[path = "droidhub/login.rs"]
mod login;
#[path = "droidhub/network.rs"]
mod network;
#[path = "droidhub/organizer.rs"]
mod organizer;
#[path = "droidhub/park_selection.rs"]
mod park_selection;
#[path = "droidhub/picker.rs"]
mod picker;
#[path = "droidhub/pilot_ui.rs"]
mod pilot_ui;
#[path = "droidhub/preflight.rs"]
mod preflight;
#[path = "droidhub/presence.rs"]
mod presence;
#[path = "droidhub/profiles.rs"]
mod profiles;
#[path = "droidhub/proxy_ui.rs"]
mod proxy_ui;
#[path = "droidhub/route.rs"]
mod route;
#[path = "droidhub/schedule_ui.rs"]
mod schedule_ui;
use droidhub_core::runner;
#[path = "droidhub/screens.rs"]
mod screens;
#[path = "droidhub/settings.rs"]
mod settings;
#[path = "droidhub/setup.rs"]
mod setup;
#[path = "droidhub/startup.rs"]
mod startup;
#[path = "droidhub/tools.rs"]
mod tools;
#[path = "droidhub/vault_ui.rs"]
mod vault_ui;
#[path = "droidhub/video.rs"]
mod video;
#[path = "droidhub/viewer.rs"]
mod viewer;
use droidhub_core::{monitor, scan};
use eframe::egui::{self, Color32, RichText};
use serde_json::json;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::{
    io,
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum ParkFilter {
    #[default]
    All,
    Ready,
    Attention,
}
impl ParkFilter {
    fn accepts(self, ready: bool) -> bool {
        match self {
            Self::All => true,
            Self::Ready => ready,
            Self::Attention => !ready,
        }
    }
}

#[derive(Default)]
struct Park {
    scripts_tab: usize,
    picker: Option<picker::Picker>,
    workspace: picker::Workspace,
    brand: Option<egui::TextureHandle>,
    card: Option<card::Card>,
    login: login::Login,
    background: background::Background,
    hotplug: hotplug_ui::Panel,
    pilot: pilot_ui::Panel,
    live: live::Live,
    health: health::Health,
    schedule: schedule_ui::Panel,
    preflight: preflight::Panel,
    page: usize,
    passport: bool,
    settings: settings::Dialogs,
    screens: screens::Screens,
    profiles: profiles::Profiles,
    vault: Option<vault_ui::Editor>,
    viewer: Option<viewer::Viewer>,
    wall: viewer::Wall,
    selected: BTreeMap<String, String>,
    marks: park_selection::Marks,
    organizer: Option<organizer::Organizer>,
    history: history::History,
    hub: hub::Hub,
    setup: setup::Setup,
    tools: tools::Tools,
    network: network::Network,
    binding_editor: bindings::Bindings,
    connectivity: connectivity::Connectivity,
    actions: actions::Actions,
    demo: bool,
    pilot_end: Option<Instant>,
    snapshot: Option<PathBuf>,
    rows: Vec<Value>,
    error: Option<String>,
    search: String,
    filter: ParkFilter,
    thumbnails: viewer::Thumbnails,
    pending: Option<mpsc::Receiver<io::Result<Vec<Value>>>>,
    updated: Option<Instant>,
    last_poll: Option<std::time::SystemTime>,
}

fn label(row: &Value) -> (&'static str, Color32) {
    match row["status"].as_str() {
        Some("ready") => ("Готов", Color32::from_rgb(82, 211, 162)),
        Some("unauthorized") => ("Нужен доступ", Color32::GOLD),
        Some("conflict") => ("Конфликт", Color32::LIGHT_RED),
        Some("offline") => ("Нет связи", Color32::LIGHT_GRAY),
        _ => ("Не подтверждён", Color32::LIGHT_GRAY),
    }
}

impl Park {
    // A reply already buffered before suspend must not repopulate the Park
    // or re-enable actions in the first frame after wake.
    fn check_poll_gap(&mut self, now: std::time::SystemTime) {
        let Some(previous) = self.last_poll.replace(now) else {
            return;
        };
        if now
            .duration_since(previous)
            .is_ok_and(|gap| gap < Duration::from_secs(10))
        {
            return;
        }
        self.pending = None;
        self.updated = None;
        self.rows.clear();
        self.marks.observe(&[], &mut self.selected);
        self.card = None;
        self.viewer = None;
        self.wall = Default::default();
        self.thumbnails = Default::default();
        self.picker = None;
        self.workspace.suspend();
        self.actions.invalidate_plan();
        self.error = Some("После паузы выполняется новая проверка подключений".into());
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let (path, demo, ctx) = (self.snapshot.clone(), self.demo, ctx.clone());
        thread::spawn(move || {
            let result = match path {
                None => scan(demo),
                Some(p) => monitor::read(&p, demo)
                    .and_then(|v| serde_json::from_value(v).map_err(Into::into)),
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        self.check_poll_gap(std::time::SystemTime::now());
        if let Some(rx) = &self.pending {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_secs(2));
                    return;
                }
                Err(_) => Err(io::Error::other("Опрос прерван")),
            };
            self.pending = None;
            self.updated = Some(Instant::now());
            self.error = result.as_ref().err().map(ToString::to_string);
            self.rows = result.unwrap_or_default();
            self.marks.observe(&self.rows, &mut self.selected);
        }
        if self.workspace.recheck(&self.rows) {
            self.actions.invalidate_plan();
            self.actions.message =
                "Состав телефонов изменился. Подтвердите новый состав заново.".into();
        }
        let interval = Duration::from_secs(2);
        if self.updated.is_none_or(|t| t.elapsed() >= interval) {
            self.refresh(ctx);
        }
        ctx.request_repaint_after(interval);
    }
}

#[test]
fn wake_discards_queued_scan_and_old_transport() {
    let (tx, rx) = mpsc::channel();
    let t = std::time::SystemTime::now();
    let mut park = Park {
        pending: Some(rx),
        rows: vec![serde_json::json!({"serial":"A"})],
        selected: BTreeMap::from([("A".into(), "17".into())]),
        ..Default::default()
    };
    park.check_poll_gap(t);
    park.check_poll_gap(t + Duration::from_secs(2));
    assert_eq!(park.selected.len(), 1);
    tx.send(Ok(park.rows.clone())).unwrap();
    park.check_poll_gap(t + Duration::from_secs(90));
    assert!(park.pending.is_none() && park.selected.is_empty() && park.rows.is_empty());
    assert!(tx.send(Ok(vec![])).is_err());
    park.rows.push(Value::Null);
    park.check_poll_gap(t);
    assert!(park.rows.is_empty());
}

impl eframe::App for Park {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(end) = self.pilot_end {
            if Instant::now() >= end {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.poll(ctx);
        self.actions.poll();

        self.screens.poll(&self.rows);
        egui::Window::new("Паспорт сборки")
            .open(&mut self.passport)
            .resizable(false)
            .show(ctx, |ui| {
                ui.heading(concat!("DroidHub Desktop ", env!("CARGO_PKG_VERSION")));
                ui.label(format!(
                    "{} · {} · {}",
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                    if cfg!(debug_assertions) {
                        "отладочная сборка"
                    } else {
                        "оптимизированная сборка"
                    }
                ));
                ui.label("Rust · egui · SQLite");
                ui.label("Локальный ADB · 127.0.0.1:5037");
            });
        let pages = [
            "Парк",
            "Скрипты",
            "Сеть",
            "Хранилище",
            "Экран телефона",
            "Hub",
            "Диагностика USB",
        ];
        let allowed = !self.demo && self.snapshot.is_none() && self.pilot_end.is_none();
        self.history.report_window(ctx);
        if self
            .history
            .process_snapshot_retry(&mut self.actions, &json!(self.selected), allowed)
        {
            self.workspace.reset(&self.rows, &self.selected);
            self.scripts_tab = 3;
            self.page = 1;
        }
        if allowed {
            self.hub.tick(ctx, self.page == 5);
        }

        self.organizer.get_or_insert_with(|| {
            organizer::Organizer::new(if self.demo || self.pilot_end.is_some() {
                None
            } else {
                std::env::home_dir().map(|p| p.join(".droidhub-native.json"))
            })
        });
        self.navigation(ctx, &pages, allowed);
        egui::TopBottomPanel::bottom("footer").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if let Some(end) = self.pilot_end {
                    ui.label(format!(
                        "Проверка · осталось {} с",
                        end.saturating_duration_since(Instant::now()).as_secs()
                    ));
                }
                ui.small(if self.demo {
                    "Демонстрационные данные"
                } else if self.snapshot.is_some() {
                    "Фоновый монитор"
                } else if self.error.is_some() {
                    "ADB недоступен"
                } else if self.updated.is_none() {
                    "Поиск устройств…"
                } else {
                    "USB"
                });
                if allowed && self.schedule.badge(ui) {
                    self.scripts_tab = 0;
                    self.page = 1;
                }
                if allowed && self.health.badge(ui) {
                    self.page = 6;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(env!("CARGO_PKG_VERSION")).small().weak(),
                            )
                            .frame(false),
                        )
                        .on_hover_text("Паспорт сборки")
                        .clicked()
                    {
                        self.passport = true;
                    }
                    if allowed {
                        for (name, available) in [
                            ("scrcpy", self.tools.paths.scrcpy.is_some()),
                            ("ADB", self.tools.paths.adb.is_some()),
                        ] {
                            if ui
                                .small_button(if available {
                                    name.to_string()
                                } else {
                                    format!("{name} · нет")
                                })
                                .clicked()
                            {
                                self.settings.open = true;
                            }
                        }
                    }
                });
            });
        });
        egui::CentralPanel::default().show(ctx, |ui| self.content(ui, pages[self.page], allowed));
        let mut dialogs = std::mem::take(&mut self.settings);
        dialogs.show(ctx, self, allowed);
        self.settings = dialogs;
        if self.page == 0 {
            if let Some(mut card) = self.card.take() {
                if card.show(ctx, self, allowed) {
                    self.card = Some(card);
                }
            }
        } else {
            self.card = None;
        }
    }
}

impl Park {
    fn content(&mut self, ui: &mut egui::Ui, title: &str, allowed: bool) {
        let ctx = ui.ctx().clone();
        if self.page != 1 || self.scripts_tab != 3 || self.actions.report.is_some() {
            self.picker = None;
        }
        if let Some(picker) = &mut self.picker {
            let (closed, selection) = picker.show(&ctx, &self.rows);
            if let Some(selection) = selection {
                self.actions.invalidate_plan();
                self.workspace.reset(&self.rows, &selection);
            }
            if closed {
                self.picker = None;
            }
        }
        let bindings = json!(self.selected);
        let selected = self.selected.keys().cloned().collect::<BTreeSet<_>>();
        ui.add_space(12.);
        if !self.actions.message.is_empty() {
            ui.label(&self.actions.message);
        }
        if self.page != 2 || !allowed {
            self.binding_editor = Default::default();
            self.profiles.clear_extra();
            self.connectivity = Default::default();
        }
        if self.page != 3 {
            self.vault = None;
        }
        if self.page != 4 || !allowed {
            self.wall = Default::default();
            self.viewer = None;
        }
        if self.page != 0 || !allowed {
            self.thumbnails = Default::default();
        }
        if self.page != 0 {
            if matches!(self.page, 5 | 6) && ui.button("В Парк").clicked() {
                self.page = 0;
                return;
            }
            if !matches!(self.page, 2 | 3) || (!allowed && self.page == 3) {
                ui.heading(title);
            }
            if !allowed {
                ui.weak("Режим просмотра. Управление доступно при прямом подключении ADB.");
            }
            ui.add_space(8.);
            match self.page {
                6 => {
                    if ui
                        .add_enabled(self.pending.is_none(), egui::Button::new("Обновить список"))
                        .clicked()
                    {
                        self.refresh(&ctx);
                    }
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        if allowed {
                            self.tools.show(ui);
                            self.login.show(ui);
                            self.background.show(ui);
                            self.preflight.show(ui, &self.selected);
                            self.health.show(ui, &self.selected);
                        }
                        self.hotplug.show(ui, allowed);
                        if self.pilot_end.is_none() {
                            self.live.show(ui, &self.selected, allowed)
                        }
                        self.pilot.show(ui);
                        self.setup.show(
                            ui,
                            &self.rows,
                            self.error.is_some(),
                            self.updated.is_some(),
                            &self.history,
                            allowed.then_some(&self.tools),
                        )
                    });
                }
                5 => {
                    if allowed {
                        self.hub.show(ui, &self.selected)
                    } else {
                        ui.label("Подключение Hub отключено в режиме просмотра.");
                    }
                }
                1 => {
                    ui.horizontal_wrapped(|ui| {
                        for (i, name) in ["Активные", "Каталог", "История запусков"]
                            .iter()
                            .enumerate()
                        {
                            ui.selectable_value(&mut self.scripts_tab, i, *name);
                        }
                        if let Some(title) = self
                            .actions
                            .report
                            .as_ref()
                            .map(|r| r.report_title())
                            .or_else(|| self.actions.workspace_title())
                        {
                            ui.selectable_value(&mut self.scripts_tab, 3, title);
                        }
                    });
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .id_salt(("scripts", self.scripts_tab))
                        .show(ui, |ui| match self.scripts_tab {
                            0 => {
                                ui.horizontal(|ui| {
                                    ui.heading("Активные сценарии");
                                    if ui.button("Каталог сценариев").clicked() {
                                        self.scripts_tab = 1;
                                    }
                                });
                                if allowed {
                                    if self.history.active(ui, &mut self.actions) {
                                        self.scripts_tab = 3;
                                    }
                                    self.schedule.show(ui);
                                } else {
                                    ui.weak("Нет активных запусков");
                                }
                            }
                            1 => {
                                let existing = self.actions.workspace_title().is_some();
                                if self.actions.catalog(ui) {
                                    if !existing {
                                        self.marks.launch(
                                            &mut self.workspace,
                                            &self.rows,
                                            &self.selected,
                                        );
                                    }
                                    self.scripts_tab = 3;
                                }
                            }
                            3 if self.actions.report.is_some() => {
                                let mut report = self.actions.report.take().unwrap();
                                let close = report.render_report(ui, &mut self.actions, allowed);
                                self.history.transfer_report_requests(&mut report);
                                if close {
                                    self.actions.message.clear();
                                    self.scripts_tab = 1;
                                } else {
                                    self.actions.report = Some(report);
                                }
                            }
                            3 => {
                                ui.heading(self.actions.description());
                                let alias = |serial: &str| {
                                    self.organizer
                                        .as_ref()
                                        .map(|org| org.alias(serial))
                                        .unwrap_or_default()
                                };
                                ui.horizontal(|ui| {
                                    ui.strong("Выбранные телефоны");
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.button("Выбрать телефоны…").clicked()
                                            {
                                                self.picker = Some(picker::Picker::new(
                                                    &self.rows,
                                                    &self.workspace.targets,
                                                    alias,
                                                ));
                                            }
                                        },
                                    );
                                });
                                self.workspace.table(ui, &self.rows, alias);
                                self.actions.scripts(
                                    ui,
                                    &json!(self.workspace.targets),
                                    allowed && picker::current(&self.rows, &self.workspace.targets),
                                );
                            }
                            _ => {
                                if self.history.show(ui, &mut self.actions, &bindings, allowed) {
                                    if self.actions.report.is_none() {
                                        self.workspace.reset(&self.rows, &self.selected);
                                    }
                                    self.scripts_tab = 3;
                                }
                                if self.history.has_selection()
                                    && ui
                                        .button("Предпросмотр ZIP-отчёта по этому запуску")
                                        .clicked()
                                {
                                    self.setup.preview_run();
                                    self.page = 6;
                                }
                            }
                        });
                }
                2 => {
                    self.network.header(ui, allowed);
                    egui::ScrollArea::vertical().id_salt(("network",self.network.cascades_tab)).show(ui,|ui|{
                        let path=history::storage_dir().join("network-module.sqlite3");
                        if self.network.cascades_tab {
                            if allowed { self.profiles.show(ui,&path); }
                        } else if allowed {
                            let devices:BTreeMap<String,String>=self.rows.iter().filter(|r|r["status"]=="ready").filter_map(|r|Some((r["serial"].as_str()?.into(),r["transport"].as_str()?.into()))).collect();
                            if ui.add_enabled(!devices.is_empty() && !self.connectivity.busy(),egui::Button::new("Проверить все телефоны")).on_hover_text("Выбрать готовые USB-телефоны и проверить локальную сеть без внешнего запроса IP").clicked(){
                                self.selected=devices.clone();
                                self.connectivity.check_all(&devices);
                            }
                            if devices.is_empty(){ui.weak("Нет подключённых USB-телефонов для проверки.");}
                            else {
                                egui::Grid::new("network-usb-list").striped(true).show(ui,|ui|{
                                    ui.strong("Телефон");ui.strong("Модель");ui.strong("USB");ui.end_row();
                                    for (serial,t) in &devices{
                                        let mut checked=self.selected.get(serial)==Some(t);
                                        if ui.add_enabled(!self.connectivity.busy(),egui::Checkbox::new(&mut checked,serial.as_str())).changed() {
                                            if checked {self.selected.insert(serial.clone(),t.clone());}else{self.selected.remove(serial);}
                                        }
                                        ui.label(self.rows.iter().find(|r|r["serial"]==serial.as_str()).and_then(|r|r["model"].as_str()).unwrap_or("—"));ui.label(t);ui.end_row();
                                    }
                                });
                            }
                            self.connectivity.show(ui,&self.selected);
                            if std::mem::take(&mut self.connectivity.refreshed){self.network.refresh_main();}
                            ui.collapsing("Настроить привязку…",|ui|self.binding_editor.show(ui,&path,&self.selected));
                        }
                        self.network.show(ui,allowed);
                    });
                }
                3 => {
                    if allowed {
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            self.vault
                                .get_or_insert_with(Default::default)
                                .show(ui, &history::storage_dir().join("vault.dhv"))
                        });
                    } else {
                        ui.label("Хранилище закрыто в режиме просмотра.");
                    }
                }
                _ => {
                    if self.selected.is_empty() && !self.screens.has_windows() {
                        self.wall = Default::default();
                        self.viewer = None;
                        egui::Frame::new()
                            .fill(Color32::from_gray(20))
                            .corner_radius(8)
                            .show(ui, |ui| {
                                ui.set_min_size(ui.available_size());
                                ui.add_space((ui.available_height() * 0.43 - 45.).max(0.));
                                ui.vertical_centered(|ui| {
                                    let (rect, _) = ui.allocate_exact_size(
                                        egui::vec2(24., 42.),
                                        egui::Sense::hover(),
                                    );
                                    let stroke =
                                        egui::Stroke::new(1.6_f32, Color32::from_gray(154));
                                    ui.painter().rect_stroke(
                                        rect,
                                        5,
                                        stroke,
                                        egui::StrokeKind::Inside,
                                    );
                                    ui.painter().line_segment(
                                        [
                                            rect.center_bottom() + egui::vec2(-4., -5.),
                                            rect.center_bottom() + egui::vec2(4., -5.),
                                        ],
                                        stroke,
                                    );
                                    ui.strong("Нет активного экрана");
                                    ui.weak("Дважды нажмите на карточку телефона в Парке.");
                                    if ui.button("В Парк").clicked() {
                                        self.page = 0;
                                    }
                                });
                            });
                        return;
                    }
                    if allowed {
                        self.screens.show(ui, &self.selected, &self.tools.paths);
                        if self
                            .wall
                            .show(ui, &self.selected, self.organizer.as_ref().unwrap())
                        {
                            self.viewer = None;
                            return;
                        }
                        self.viewer
                            .get_or_insert_with(Default::default)
                            .show(ui, &self.selected);
                    }
                }
            }
            return;
        }
        let ready = self.rows.iter().filter(|v| v["status"] == "ready").count();
        let missing = self.marks.missing(&self.rows);
        let inventory = self.hub.inventory(&self.rows);
        let (extra, attention) = inventory.extra_counts();
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            ui.heading("Парк");
            for (filter, label, count) in [
                (
                    ParkFilter::All,
                    "Все",
                    self.rows.len() + missing.len() + extra,
                ),
                (ParkFilter::Ready, "Готовы", ready),
                (
                    ParkFilter::Attention,
                    "Требуют внимания",
                    self.rows.len() + missing.len() - ready + attention,
                ),
            ] {
                ui.selectable_value(&mut self.filter, filter, format!("{label} · {count}"));
            }
            if ui
                .add_enabled(self.pending.is_none(), egui::Button::new("Обновить"))
                .clicked()
            {
                refresh = true;
            }
        });
        let org = self.organizer.as_mut().unwrap();
        ui.horizontal_wrapped(|ui| {
            if ui.button("Подключить телефон…").clicked() {
                self.page = 6;
            }
            ui.label("Поиск:");
            let find = ui.input_mut(|i| {
                i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)
                    || i.consume_key(egui::Modifiers::CTRL, egui::Key::F)
            });
            let mut field = egui::TextEdit::singleline(&mut self.search)
                .desired_width(154.)
                .show(ui);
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
                field.response.surrender_focus();
            }
            org.toolbar(ui, &self.marks.all(&self.selected));
        });
        let query = self.search.trim().to_lowercase();
        let visible = |row: &Value| {
            let Some(serial) = row["serial"].as_str() else {
                return false;
            };
            self.filter.accepts(row["status"] == "ready")
                && org.matches(serial)
                && (inventory.matches(serial, &query)
                    || [
                        serial,
                        row["model"].as_str().unwrap_or_default(),
                        &org.alias(serial),
                        label(row).0,
                    ]
                    .iter()
                    .any(|text| text.to_lowercase().contains(&query)))
        };
        let visible_rows: Vec<_> = self
            .rows
            .iter()
            .chain(&missing)
            .filter(|row| visible(row))
            .collect();
        let visible_ids: BTreeSet<_> = visible_rows
            .iter()
            .filter_map(|row| row["serial"].as_str())
            .filter(|s| droidhub_core::pilot_usb::local(s))
            .map(String::from)
            .collect();
        self.marks.filter(&mut self.selected, &visible_ids);
        let ready_rows: BTreeMap<_, _> = visible_rows
            .iter()
            .filter(|row| row["status"] == "ready")
            .filter_map(|row| {
                Some((
                    row["serial"].as_str()?.to_owned(),
                    row["transport"].as_str()?.to_owned(),
                ))
            })
            .collect();
        let ready_rows: BTreeMap<_, _> = ready_rows
            .into_iter()
            .filter(|(s, t)| park_selection::valid(&self.rows, s, t))
            .collect();
        egui::TopBottomPanel::bottom("selection")
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_gray(36))
                    .corner_radius(10)
                    .inner_margin(10),
            )
            .show_inside(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.small(self.marks.summary(&self.selected));
                    if ui
                        .add_enabled(
                            !visible_ids.is_empty(),
                            egui::Button::new("Выбрать видимые"),
                        )
                        .clicked()
                    {
                        for s in &visible_ids {
                            self.marks
                                .mark(&mut self.selected, s, ready_rows.get(s), true);
                        }
                    }
                    if ui
                        .add_enabled(
                            !self.marks.all(&self.selected).is_empty(),
                            egui::Button::new("Снять выбор"),
                        )
                        .clicked()
                    {
                        self.selected.clear();
                        self.marks.clear();
                    }
                    if allowed {
                        let targets = ready_rows
                            .clone()
                            .into_iter()
                            .filter(|(s, t)| self.selected.get(s) == Some(t))
                            .collect();
                        self.thumbnails.controls(ui, &targets);
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            allowed && self.screens.has_windows(),
                            egui::Button::new("Закрыть окна"),
                        )
                        .clicked()
                    {
                        self.screens.stop();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let enabled = allowed && !self.selected.is_empty();
                        if ui
                            .add_enabled(
                                enabled,
                                egui::Button::new("Экран телефона")
                                    .fill(Color32::from_rgb(29, 92, 194)),
                            )
                            .clicked()
                        {
                            self.page = 4;
                        }
                        if ui
                            .add_enabled(
                                self.marks.visible_count(&self.selected) > 0,
                                egui::Button::new("Запустить сценарий…"),
                            )
                            .clicked()
                        {
                            self.actions.choose_phone_diagnostics();
                            self.marks
                                .launch(&mut self.workspace, &self.rows, &self.selected);
                            self.scripts_tab = 3;
                            self.page = 1;
                        }
                        if ui
                            .add_enabled(enabled, egui::Button::new("Прокси…"))
                            .clicked()
                        {
                            self.page = 2;
                            self.network.cascades_tab = false;
                            self.connectivity.reveal_proxy(&self.selected);
                        }
                    });
                });
            });
        if selected.len() == 1 {
            org.edit_alias(ui, selected.first().unwrap());
        }
        if let Some(error) = &self.error {
            ui.colored_label(
                Color32::LIGHT_RED,
                if self.snapshot.is_some() {
                    "Нет актуальных данных монитора"
                } else {
                    "Не удалось получить список ADB"
                },
            );
            ui.weak(error);
        }
        if self.updated.is_none() && !inventory.has_extra() {
            if refresh {
                self.refresh(&ctx);
            }
            return;
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            let mut count = 0;
            for row in visible_rows {
                let field = |key: &str| row[key].as_str().unwrap_or("—");
                let serial = field("serial");
                let alias = org.alias(serial);
                count += 1;
                let (status, color) = label(row);
                ui.separator();
                ui.horizontal(|ui| {
                    self.thumbnails.tile(ui, serial, field("transport"));
                    let mut checked =
                        self.selected.contains_key(serial) || self.marks.checked(serial);
                    if ui
                        .add_enabled(
                            droidhub_core::pilot_usb::local(serial),
                            egui::Checkbox::without_text(&mut checked),
                        )
                        .changed()
                    {
                        self.marks.mark(
                            &mut self.selected,
                            serial,
                            ready_rows.get(serial),
                            checked,
                        );
                    }
                    ui.vertical(|ui| {
                        if !alias.is_empty() {
                            ui.strong(&alias);
                        }
                        let model = ui.add(
                            egui::Label::new(RichText::new(field("model")).strong().size(17.))
                                .sense(egui::Sense::click()),
                        );
                        if model.double_clicked() && allowed && row["status"] == "ready" {
                            self.marks.clear();
                            self.selected = BTreeMap::from([(
                                serial.to_owned(),
                                field("transport").to_owned(),
                            )]);
                            self.card = None;
                            self.page = 4;
                        } else if model.clicked()
                            && !serial.contains(':')
                            && !serial.to_ascii_lowercase().starts_with("emulator-")
                        {
                            self.card = Some(card::Card::new(row));
                        }
                        if row["missing"] == true {
                            ui.weak(format!(
                                "{serial} · Последняя связь {} с назад",
                                self.marks.age(serial)
                            ));
                        } else {
                            ui.monospace(format!(
                                "{}    USB {}    ID {}",
                                field("serial"),
                                field("usb"),
                                field("transport")
                            ));
                        }
                        inventory.linked(ui, serial);
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.colored_label(color, status);
                        if !serial.contains(':')
                            && !serial.to_ascii_lowercase().starts_with("emulator-")
                            && ui.small_button("Карточка").clicked()
                        {
                            self.card = Some(card::Card::new(row));
                        }
                        if allowed && row["status"] == "ready" {
                            let screen = ui
                                .small_button("Экран")
                                .on_hover_text("Выбрать только этот телефон и перейти к просмотру")
                                .clicked();
                            let diagnostics = ui
                                .small_button("Диагностика")
                                .on_hover_text(
                                    "Выбрать только этот телефон и открыть параметры диагностики",
                                )
                                .clicked();
                            if screen || diagnostics {
                                self.marks.clear();
                                self.selected = BTreeMap::from([(
                                    serial.to_owned(),
                                    field("transport").to_owned(),
                                )]);
                                if diagnostics {
                                    self.actions.choose_phone_diagnostics();
                                    self.workspace.reset(&self.rows, &self.selected);
                                    self.scripts_tab = 3;
                                    self.page = 1;
                                } else {
                                    self.page = 4;
                                }
                            }
                        }
                    });
                });
                ui.add_space(6.);
            }
            if self.filter != ParkFilter::Ready {
                count +=
                    inventory.show_extra(ui, org, &query, self.filter == ParkFilter::Attention);
            }
            if count == 0 {
                let empty = self.rows.is_empty() && missing.is_empty() && !inventory.has_extra();
                ui.add_space((ui.available_height() * 0.43 - 36.).max(0.));
                ui.vertical_centered(|ui| {
                    ui.strong(if empty {
                        "Нет подключенных USB-устройств"
                    } else {
                        "Нет устройств, соответствующих фильтру"
                    });
                    ui.weak(if empty {
                        "Подключите телефон по USB и разрешите отладку на его экране."
                    } else {
                        "Измените поиск, статус или группу."
                    });
                });
            }
        });
        if refresh {
            self.refresh(&ctx);
        }
    }
}

#[path = "droidhub/benchmark.rs"]
mod benchmark;
fn main() -> eframe::Result {
    droidhub_core::verify_package::retain_revision();
    let cli: Vec<_> = std::env::args_os().skip(1).collect();
    match droidhub_core::maintenance::dispatch(&cli) {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
    if let [op, flags @ ..] = cli.as_slice() {
        if op == "--benchmark-park" {
            let quick = match flags {
                [] => false,
                [flag] if flag == "--quick" => true,
                _ => std::process::exit(2),
            };
            println!("{}", benchmark::run(quick));
            return Ok(());
        }
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--local-monitor")
    {
        if monitor::run(&background::path(), false).is_err() {
            std::process::exit(1);
        }
        return Ok(());
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--native-worker")
    {
        runner::entry();
        return Ok(());
    }
    let mut park = Park::default();
    let mut login_launch = false;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--pilot-window" {
            let duration = args
                .next()
                .and_then(|v| v.to_str()?.parse::<u64>().ok())
                .filter(|n| (1..=86400).contains(n))
                .expect("Недопустимая длительность");
            park.pilot_end = Some(Instant::now() + Duration::from_secs(duration));
            continue;
        }
        if arg == "--login" {
            login_launch = true;
            continue;
        }
        if arg == "--demo" {
            park.demo = true;
        } else if arg == "--snapshot" {
            park.snapshot = Some(args.next().expect("Укажите файл монитора").into());
        } else {
            panic!("Неизвестный параметр");
        }
    }
    let mut _window_lock = None;
    if !park.demo && park.snapshot.is_none() && park.pilot_end.is_none() {
        let dir = history::storage_dir();
        if std::fs::create_dir_all(&dir).is_ok() {
            if let Ok(file) = std::fs::File::options()
                .create(true)
                .write(true)
                .truncate(false)
                .open(dir.join("native-window.lock"))
            {
                match file.try_lock() {
                    Ok(()) => _window_lock = Some(file),
                    Err(std::fs::TryLockError::WouldBlock) if login_launch => return Ok(()),
                    Err(_) => {}
                }
            }
        }
        if login_launch {
            park.schedule.resume_login();
            #[cfg(any(windows, target_os = "macos"))]
            park.background.resume_login();
        }
        match runner::resume(&runner::path()) {
            Ok(Some(id)) => {
                park.actions.run = id;
                park.actions.message =
                    "Фоновый запуск продолжается. Статус и отмена доступны в разделе «Скрипты»."
                        .into();
            }
            Ok(None) => {}
            Err(e) => park.actions.message = format!("Ошибка восстановления журнала: {e}"),
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1040., 620.])
            .with_min_inner_size([940., 540.]),
        ..Default::default()
    };
    eframe::run_native(
        "DroidHub",
        options,
        Box::new(move |cc| {
            chrome::theme(&cc.egui_ctx);
            Ok(Box::new(park))
        }),
    )
}

#[test]
fn park_filters_separate_ready_usb_from_attention() {
    for ready in [true, false] {
        assert!(ParkFilter::All.accepts(ready));
        assert_eq!(ParkFilter::Ready.accepts(ready), ready);
        assert_eq!(ParkFilter::Attention.accepts(ready), !ready);
    }
}

#[test]
fn script_selection_is_separate_and_reconnect_requires_confirmation() {
    let mut park = Park {
        rows: vec![json!({"serial":"A","transport":"7","status":"ready","usb":"1"})],
        selected: BTreeMap::from([("A".into(), "7".into())]),
        updated: Some(Instant::now()),
        ..Default::default()
    };
    park.actions.choose_phone_diagnostics();
    park.workspace.reset(&park.rows, &park.selected);
    park.selected.clear();
    assert_eq!(park.workspace.targets["A"], "7");
    assert!(park.workspace.excluded.is_empty());
    let ctx = egui::Context::default();
    park.rows[0]["transport"] = json!("9");
    park.poll(&ctx);
    assert!(park.workspace.targets.is_empty());
    assert!(park.workspace.excluded.contains_key("A"));
    park.rows[0]["transport"] = json!("7");
    park.poll(&ctx);
    assert!(park.workspace.targets.is_empty());
    assert!(park.workspace.excluded.contains_key("A"));
    assert!(park.selected.is_empty());
    assert!(!park.actions.busy());
}
