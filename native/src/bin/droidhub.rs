#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
#[path = "droidhub/park_table.rs"]
mod park_table;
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
#[path = "droidhub/network_actions.rs"]
mod network_actions;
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
#[path = "droidhub/saved_plans.rs"]
mod saved_plans;
#[path = "droidhub/schedule_ui.rs"]
mod schedule_ui;
use droidhub_core::runner;
#[path = "droidhub/screen_open.rs"]
mod screen_open;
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
    saved_plans: saved_plans::SavedPlans,
    displayed_scripts_tab: Option<usize>,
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
    opening: screen_open::Opening,
    usb_table: screens::UsbTable,
    profiles: profiles::Profiles,
    vault: Option<vault_ui::Editor>,
    demo_vault: std::cell::RefCell<droidhub_core::vault::DemoVault>,
    viewer: Option<viewer::Viewer>,
    wall: viewer::Wall,
    selected: BTreeMap<String, String>,
    marks: park_selection::Marks,
    organizer: Option<organizer::Organizer>,
    history: history::History,
    hub: hub::Hub,
    setup: setup::Setup,
    wizard: Option<setup::Wizard>,
    tools: tools::Tools,
    network: network::Network,
    binding_editor: bindings::Bindings,
    network_selected: BTreeMap<String, String>,
    connectivity: connectivity::Connectivity,
    actions: actions::Actions,
    demo: bool,
    pilot_end: Option<Instant>,
    snapshot: Option<PathBuf>,
    rows: Vec<Value>,
    error: Option<String>,
    search: String,
    filter: ParkFilter,
    table_view: bool,
    current_row: Option<egui::Id>,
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
        Some("reconnecting") => ("Переподключение", Color32::GOLD),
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
        self.network_selected.clear();
        self.connectivity = Default::default();
        self.opening = Default::default();
        self.card = None;
        self.current_row = None;
        self.usb_table = Default::default();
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
            let mut next = result.unwrap_or_default();
            // A restarted ADB server can reuse transport IDs for a different USB port.
            // Require one fresh inventory before accepting that connection again.
            for row in &mut next {
                if row["status"] == "ready"
                    && self.rows.iter().any(|old| {
                        old["serial"] == row["serial"]
                            && old["status"] == "ready"
                            && old["transport"] == row["transport"]
                            && old["usb"] != row["usb"]
                    })
                {
                    row["status"] = json!("reconnecting");
                }
            }
            self.rows = next;
            self.marks.observe(&self.rows, &mut self.selected);
            self.recheck_network_selection();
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

        self.screens.poll(&self.rows, |s| {
            self.organizer
                .as_ref()
                .map(|org| org.alias(s))
                .unwrap_or_default()
        });
        if self.screens.queued_count() > 0 {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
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
            "Список устройств (USB)",
            "Привязки USB и Hub",
        ];
        let allowed = !self.demo && self.snapshot.is_none() && self.pilot_end.is_none();
        self.history.report_window(ctx);
        if self
            .history
            .process_snapshot_retry(&mut self.actions, &json!(self.selected), allowed)
        {
            self.workspace.reset(&self.rows, &self.actions.retry_target());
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
                let summary = self.footer_summary();
                let width = (ui.available_width() - if allowed { 325. } else { 80. }).max(60.);
                ui.add_space(10.);
                ui.allocate_ui_with_layout(
                    egui::vec2((width - 10.).min(545.), 22.),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.add(egui::Label::new(RichText::new(&summary).size(14.).weak()).truncate())
                            .on_hover_text(&summary);
                    },
                );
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
                                .add(
                                    egui::Button::new(
                                        RichText::new(if available {
                                            format!("• {name}")
                                        } else {
                                            format!("• {name} не найден")
                                        })
                                        .small()
                                        .color(
                                            if available {
                                                Color32::from_rgb(94, 194, 138)
                                            } else {
                                                Color32::from_rgb(226, 158, 91)
                                            },
                                        ),
                                    )
                                    .frame(false),
                                )
                                .clicked()
                            {
                                self.settings.paths = true;
                            }
                        }
                    }
                });
            });
        });
        if let Some(editor) = &mut self.vault {
            editor.guard_navigation(ctx, &mut self.page);
        }
        let mut panel = egui::CentralPanel::default();
        if self.page <= 4 {
            panel = panel.frame(egui::Frame::central_panel(&ctx.style()).inner_margin(
                egui::Margin::symmetric(if self.page == 1 { 32 } else { 18 }, 14),
            ));
        }
        panel.show(ctx, |ui| self.content(ui, pages[self.page], allowed));
        self.screen_dialog(ctx, allowed);
        if let Some(mut wizard) = self.wizard.take() {
            if wizard.show(ctx, self, allowed) {
                self.wizard = Some(wizard);
            }
        }
        let mut dialogs = std::mem::take(&mut self.settings);
        dialogs.show(ctx, self, allowed);
        self.settings = dialogs;
        if self.page != 0 {
            self.card = None;
        }
    }
}

impl Park {
    fn content(&mut self, ui: &mut egui::Ui, title: &str, allowed: bool) {
        let ctx = ui.ctx().clone();
        if self.page != 1 {
            self.displayed_scripts_tab = None;
        }
        if self.page != 1 || self.scripts_tab != 3 || self.actions.report.is_some() {
            self.picker = None;
        }
        if let Some(picker) = &mut self.picker {
            let (closed, selection) = picker.show(&ctx, &self.rows);
            if let Some(selection) = selection {
                self.actions.invalidate_plan();
                self.workspace = selection;
            }
            if closed {
                self.picker = None;
            }
        }
        let bindings = json!(self.selected);
        if self.page > 4 { ui.add_space(12.); }
        if !self.actions.message.is_empty() {
            ui.label(&self.actions.message);
        }
        if self.page != 2 { self.profiles.close_editor(); }
        if self.page != 2 || !allowed {
            self.binding_editor = Default::default();
            self.connectivity = Default::default();
        }
        if self.page != 3 {
            self.vault = None;
        }
        if self.page == 0 || self.page == 4 {
            self.opening.notice(ui);
        }
        if self.page != 4 || !allowed {
            if allowed {
                self.opening.away();
            } else {
                self.opening.leave();
            }
            self.wall = Default::default();
            self.viewer = None;
        }
        if self.page != 8 || !allowed {
            self.hub.leave_links();
        }
        if self.page != 7 {
            self.usb_table = Default::default();
        }
        if self.page != 0 || !allowed {
            self.thumbnails = Default::default();
        }
        if self.page != 0 {
            if matches!(self.page, 5..=8) && ui.button("В Парк").clicked() {
                self.page = 0;
                return;
            }
            if self.page > 4 {
                ui.heading(title);
            }
            if !allowed && self.page > 4 {
                ui.weak("Режим просмотра. Управление доступно при прямом подключении ADB.");
            }
            if self.page > 4 {
                ui.add_space(8.);
            }
            match self.page {
                8 => {
                    if allowed && self.hub.show_links(ui, &self.rows) {
                        self.page = 5;
                    }
                }
                7 => {
                    let mut table = std::mem::take(&mut self.usb_table);
                    table.show(ui, self, allowed);
                    self.usb_table = table;
                }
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
                        ui.spacing_mut().button_padding = egui::vec2(12., 6.);
                        ui.visuals_mut().selection.bg_fill = Color32::from_gray(49);
                        ui.visuals_mut().selection.stroke.color = Color32::from_gray(236);
                        for (i, name) in ["Активные", "Каталог", "История запусков"]
                            .iter()
                            .enumerate()
                        {
                            let text = RichText::new(*name).font(chrome::bold(ui, 15.)).color(
                                Color32::from_gray(if self.scripts_tab == i { 236 } else { 154 }),
                            );
                            ui.selectable_value(&mut self.scripts_tab, i, text);
                        }
                        if let Some(title) = self
                            .actions
                            .report
                            .as_ref()
                            .map(|r| r.report_title())
                            .or_else(|| self.actions.workspace_title())
                        {
                            ui.selectable_value(&mut self.scripts_tab, 3, RichText::new(title).font(chrome::bold(ui,15.)));
                        }
                    });
                    ui.add_space(11.);
                    let entering = self.displayed_scripts_tab.replace(self.scripts_tab)
                        != Some(self.scripts_tab);
                    if entering && allowed {
                        self.history.enter_tab(self.scripts_tab);
                    }
                    egui::ScrollArea::vertical()
                        .id_salt(("scripts", self.scripts_tab))
                        .show(ui, |ui| match self.scripts_tab {
                            0 => {
                                let org = self.organizer.as_ref();
                                self.history.active(
                                    ui,
                                    &mut self.actions,
                                    allowed,
                                    |serial| org.map(|o| o.alias(serial)).unwrap_or_default(),
                                    &mut self.scripts_tab,
                                    &self.schedule,
                                );
                                if allowed {
                                    self.schedule.show(ui);
                                    self.saved_plans.show(ui, |serial| {
                                        org.map(|o| o.alias(serial)).unwrap_or_default()
                                    });
                                }
                            }
                            1 => {
                                let existing = self.actions.workspace_title().is_some();
                                if let Some(card) = self.actions.catalog(ui, entering) {
                                    if let catalog::Card::Archive(id) = card {
                                        self.history.choose_archive(id, &self.actions.run);
                                        self.scripts_tab = 2;
                                        return;
                                    }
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
                                let close = report.render_report(
                                    ui,
                                    &mut self.actions,
                                    &self.rows,
                                    |serial| self.organizer.as_ref().map(|org| org.alias(serial)).unwrap_or_default(),
                                    allowed,
                                );
                                self.history.transfer_report_requests(&mut report);
                                if close {
                                    self.actions.message.clear();
                                    self.scripts_tab = 1;
                                } else {
                                    self.actions.report = Some(report);
                                }
                            }
                            3 => {
                                chrome::surface().show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().interact_size.y = 31.;
                                    ui.spacing_mut().item_spacing.y = 10.;
                                    ui.label(RichText::new(self.actions.description()).font(chrome::bold(ui,19.)));
                                    let alias = |serial: &str| {
                                        self.organizer
                                            .as_ref()
                                            .map(|org| org.alias(serial))
                                            .unwrap_or_default()
                                    };
                                    ui.horizontal(|ui| {
                                        ui.weak("Выбранные телефоны");
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui.add_enabled(!self.actions.busy(), egui::Button::new(RichText::new("Выбрать телефоны…").size(16.))).clicked()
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
                                    let inventory = self.hub.inventory(&self.rows);
                                    self.workspace.table(ui, &self.rows, alias, |serial, tid| {
                                        self.marks.charge(serial, tid, inventory.charge(serial))
                                    });
                                    self.actions.scripts(
                                        ui,
                                        &json!(self.workspace.targets),
                                        &self.workspace.excluded,
                                        allowed && picker::current(&self.rows, &self.workspace.targets),
                                        self.demo.then_some(&mut self.history),
                                        picker::current(&self.rows, &self.workspace.targets),
                                    );
                                });
                            }
                            _ => {
                                if self.demo {
                                    if !self.history.demo_archive(ui) {
                                        if let Some(view) = self.history.preview_history(ui) {
                                            self.actions.open_report(view);
                                            self.scripts_tab = 3;
                                            ui.ctx().request_repaint();
                                        }
                                    }
                                    return;
                                }
                                if allowed && self.history.google_archive() {
                                    let org = self.organizer.as_ref();
                                    self.saved_plans.show(ui, |serial| {
                                        org.map(|o| o.alias(serial)).unwrap_or_default()
                                    });
                                }
                                let org = self.organizer.as_ref();
                                if self.history.show(ui, &mut self.actions, &bindings, &self.rows,
                                    |serial| org.map(|o| o.alias(serial)).unwrap_or_default(), allowed) {
                                    if self.actions.report.is_none() {
                                        self.workspace.reset(&self.rows, &self.actions.retry_target());
                                    }
                                    self.scripts_tab = 3;
                                }
                                if std::mem::take(&mut self.history.export_requested)
                                    && self.history.has_selection()
                                {
                                    self.setup.preview_run();
                                    self.page = 6;
                                }
                            }
                        });
                }
                2 => {
                    let devices = self.network_targets();
                    if self.network.header(ui, allowed, !devices.is_empty() && !self.connectivity.busy(),self.profiles.demo_active()) && allowed {
                        self.connectivity.check_all(&devices, &self.network_selected);
                    }
                    let height = ui.available_height();
                    egui::ScrollArea::vertical()
                        .id_salt(("network", self.network.cascades_tab))
                        .show(ui, |ui| {
                            let path = history::storage_dir().join("network-module.sqlite3");
                            if self.network.cascades_tab {
                                if allowed {
                                    self.profiles.show(ui, &path);
                                    if std::mem::take(&mut self.profiles.changed) {
                                        self.network.refresh_main();
                                        ui.ctx().request_repaint();
                                    }
                                } else if self.demo && self.snapshot.is_none() && self.pilot_end.is_none() {
                                    self.profiles.show_demo(ui);
                                } else {
                                    profiles::Profiles::preview(ui);
                                }
                            } else if allowed {
                                self.network_phones(ui, &path, &devices, height);
                            } else {
                                network::empty_phones(ui, height);
                            }
                            self.network.show(ui, allowed);
                        });
                }
                3 => {
                    let editor = self.vault.get_or_insert_with(Default::default);
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        if allowed {
                            editor.show(ui,vault_ui::Store::Disk(&history::storage_dir().join("vault.dhv")));
                        } else if self.demo && self.snapshot.is_none() && self.pilot_end.is_none() {
                            editor.show(ui, vault_ui::Store::Demo(&self.demo_vault));
                        } else {
                            editor.preview(ui);
                        }
                    });
                }
                _ => {
                    if !allowed || (self.selected.is_empty()
                        && !self.screens.has_windows()
                        && !self.opening.has_slots())
                    {
                        self.opening.leave();
                        self.wall = Default::default();
                        self.viewer = None;
                        if viewer::Inspector::empty(ui) {
                            self.page = 0;
                        }
                        return;
                    }
                    if !self.opening.has_slots() { ui.heading(title); }
                    if allowed {
                        if self.show_embedded(ui) {
                            return;
                        }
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
        egui::SidePanel::right("park-details")
            .exact_width(if ui.available_width() < 760. { 230. } else { 260. })
            .show_separator_line(false)
            .frame(egui::Frame::new().inner_margin(egui::Margin {
                left: 12,
                ..Default::default()
            }))
            .resizable(false)
            .show_inside(ui, |ui| {
                egui::Frame::new()
                    .fill(Color32::from_gray(36))
                    .corner_radius(12)
                    .stroke(egui::Stroke::new(1_f32, Color32::from_gray(46)))
                    .inner_margin(11)
                    .show(ui, |ui| {
                        ui.set_min_size(ui.available_size());
                        if let Some(mut card) = self.card.take() {
                            if card.docked(ui, self, allowed) {
                                self.card = Some(card);
                            }
                        } else {
                            let hint = if self.table_view {
                                "Выберите телефон в таблице"
                            } else {
                                "Выберите телефон в сетке"
                            };
                            ui.vertical_centered(|ui| {
                                ui.add_space((ui.available_height() * 0.45 - 8.).max(0.));
                                ui.weak(hint);
                            });
                        }
                    });
            });
        if self.page != 0 {
            return;
        }
        ui.spacing_mut().button_padding.x = 5.;
        ui.spacing_mut().item_spacing.x = 4.;
        let ready = self.rows.iter().filter(|v| v["status"] == "ready").count();
        let org = self.organizer.as_mut().unwrap();
        self.marks.include_group(org.active_members());
        let missing = self.marks.missing(&self.rows);
        let inventory = self.hub.inventory(self.rows.iter().chain(&missing));
        let (extra, attention) = inventory.extra_counts();
        let mut refresh = false;
        let compact = ui.available_width() < 610.;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = 31.;
            ui.label(RichText::new("Парк").font(chrome::bold(ui, 23.)));
            let narrow = ui.available_width() < 440.;
            ui.spacing_mut().button_padding.x = if narrow { 3. } else { 8. };
            ui.visuals_mut().selection.bg_fill = Color32::from_gray(49);
            ui.visuals_mut().selection.stroke.color = Color32::from_gray(236);
            for (filter, label, count) in [
                (
                    ParkFilter::All,
                    "Все",
                    self.rows.len() + missing.len() + extra,
                ),
                (ParkFilter::Ready, "Готовы", ready),
                (
                    ParkFilter::Attention,
                    "Внимание",
                    self.rows.len() + missing.len() - ready + attention,
                ),
            ] {
                let mut text = RichText::new(format!("{label} · {count}")).size(15.);
                if filter == ParkFilter::Attention && count > 0 {
                    text = text.color(Color32::from_rgb(240, 165, 82));
                }
                let selected = self.filter == filter;
                let fill = if selected { 49 } else { 37 };
                let border = Color32::from_gray(if selected { 66 } else { 46 });
                let pill = egui::Button::new(text)
                    .selected(selected)
                    .fill(Color32::from_gray(fill))
                    .stroke(egui::Stroke::new(1_f32, border));
                if ui.add(pill).clicked() {
                    self.filter = filter;
                }
            }
            let switch = if self.table_view { "Сетка" } else { "Таблица" };
            if ui.button(switch).clicked() {
                self.table_view = !self.table_view;
            }
            let mut controls = |ui: &mut egui::Ui| {
                if ui.add_enabled(self.pending.is_none(), egui::Button::new("Обновить")).clicked() {
                    refresh = true;
                    if compact { ui.close(); }
                }
                if ui.button("Подключить телефон…").clicked() {
                    self.wizard = Some(setup::Wizard::default());
                    if compact { ui.close(); }
                }
            };
            if compact {
                ui.menu_button("USB…", controls);
            } else {
                controls(ui);
            }
        });
        let mut focus_list = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = 31.;
            let find = self.wizard.is_none()
                && ui.input_mut(|i| {
                    i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)
                        || i.consume_key(egui::Modifiers::CTRL, egui::Key::F)
                });
            let mut field = egui::TextEdit::singleline(&mut self.search)
                .hint_text("Поиск")
                .margin(egui::Margin::symmetric(5, 6))
                .desired_width(142.)
                .show(ui);
            if find {
                field.response.request_focus();
                let mut range = egui::text::CCursorRange::default();
                range.primary.index = self.search.chars().count();
                field.state.cursor.set_char_range(Some(range));
                field.state.store(ui.ctx(), field.response.id);
            }
            if self.wizard.is_none()
                && (field.response.has_focus() || field.response.lost_focus())
                && ui.input(|i| i.key_pressed(egui::Key::Escape))
            {
                self.search.clear();
                field.response.surrender_focus();
                focus_list = true;
            }
            org.toolbar(ui, &self.marks.all(&self.selected), &self.marks);
        });
        ui.add_space(10.);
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
        // Logical selection outlives widget focus (search, toolbar and group picker).
        // Keep the USB route in the key so a replacement never inherits a click.
        let keys = park_table::row_keys(ui, &visible_rows);
        let previous = self.current_row;
        let current_index = previous.and_then(|id| keys.iter().position(|k| *k == id))
            .or_else(|| (!keys.is_empty()).then_some(0));
        self.current_row = current_index.map(|i| keys[i]);
        if previous != self.current_row {
            self.card = None;
            ctx.request_repaint();
        }
        let fresh = allowed && self.error.is_none()
            && self.updated.is_some_and(|at| at.elapsed() < Duration::from_secs(5));
        let current_target = current_index
            .filter(|_| fresh && previous == self.current_row)
            .and_then(|i| visible_rows[i]["serial"].as_str())
            .and_then(|s| ready_rows.get_key_value(s));
        egui::TopBottomPanel::bottom("selection")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_gray(36))
                    .corner_radius(10)
                    .inner_margin(10),
            )
            .show_inside(ui, |ui| {
                ui.spacing_mut().interact_size.y = 30.;
                if ui.available_width() >= 500. {
                    ui.style_mut().text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(15.));
                }
                ui.horizontal_wrapped(|ui| {
                    let summary = self.marks.summary(&self.selected);
                    if self.table_view && ui.available_width() >= 525. {
                        ui.strong(summary);
                    } else {
                        ui.weak(format!("Выбрано: {}", self.marks.all(&self.selected).len()))
                            .on_hover_text(summary);
                    }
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
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.available_width() < 525. {
                        ui.spacing_mut().button_padding.x = 2.;
                    }
                    if ui
                        .add_enabled(
                            allowed && self.screens.has_selected(&self.selected, &ready_rows),
                            egui::Button::new("Закрыть окна"),
                        )
                        .clicked()
                    {
                        self.screens.stop_selected(&self.selected, &ready_rows);
                    }
                    let enabled = fresh && !self.selected.is_empty();
                    // A press and release must belong to the same USB row.
                    let single = self.table_view && ui.push_id(("open-current", self.current_row), |ui| {
                        ui.add_enabled(current_target.is_some(), egui::Button::new("Экран телефона"))
                            .on_hover_text("Открыть текущую строку без изменения отметок")
                            .clicked()
                    }).inner;
                    if single {
                        if let Some((serial, tid)) = current_target {
                            self.opening.embed(vec![(serial.clone(), tid.clone())]);
                            self.page = 4;
                        }
                    }
                    let layout = egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true);
                    ui.with_layout(layout, |ui| {
                        if ui
                            .add_enabled(
                                fresh && self.marks.visible_count(&self.selected) > 0,
                                egui::Button::new("Открыть экраны")
                                    .fill(Color32::from_rgb(29, 92, 194)),
                            )
                            .clicked()
                        {
                            if self.opening.request(
                                &visible_rows,
                                &self.selected,
                                &self.marks,
                                |s| org.alias(s),
                            ) {
                                self.page = 4;
                            }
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
                            self.network_selected.clone_from(&self.selected);
                            self.connectivity.reveal_proxy(&self.network_selected);
                        }
                    });
                });
            });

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
        if self.updated.is_none() && missing.is_empty() && !inventory.has_extra() {
            if refresh {
                self.refresh(&ctx);
            }
            return;
        }
        let table = self.table_view;
        let columns = if table { 1 } else { park_columns(ui.available_width()) };
        let width = if table { ui.available_width().max(461.) } else { 164. };
        let page_rows = ((ui.available_height() - park_table::HEIGHT) / (park_table::HEIGHT + 2.)).floor().max(1.) as usize;
        let mut focus = if focus_list { current_index } else { None };
        let mut toggle = None;
        let mut open = None;
        if self.wizard.is_none() {
            if let Some(i) = keys.iter().position(|id| ui.memory(|m| m.has_focus(*id))) {
                ui.input_mut(|input| {
                    let mut pressed = |key| input.consume_key(egui::Modifiers::NONE, key);
                    if pressed(egui::Key::ArrowDown) {
                        focus = Some((i + columns).min(keys.len() - 1));
                    }
                    if pressed(egui::Key::ArrowUp) {
                        focus = Some(i.saturating_sub(columns));
                    }
                    if pressed(egui::Key::ArrowLeft) {
                        focus = Some(i.saturating_sub(1));
                    }
                    if pressed(egui::Key::ArrowRight) {
                        focus = Some((i + 1).min(keys.len() - 1));
                    }
                    if table && pressed(egui::Key::PageDown) {
                        focus = Some((i + page_rows).min(keys.len() - 1));
                    }
                    if table && pressed(egui::Key::PageUp) {
                        focus = Some(i.saturating_sub(page_rows));
                    }
                    if pressed(egui::Key::Home) {
                        focus = Some(0);
                    }
                    if pressed(egui::Key::End) {
                        focus = Some(keys.len() - 1);
                    }
                    if pressed(egui::Key::Space) {
                        toggle = Some(i);
                    }
                    if pressed(egui::Key::Enter) {
                        open = Some(i);
                    }
                });
            }
        }
        let keyboard_target = focus;
        let mut candidates = viewer::Candidates::default();
        ui.add_space(1.);
        let grid_height = ui.available_height();
        let body = |ui: &mut egui::Ui| {
            egui::ScrollArea::vertical()
                .id_salt(("park-content", table))
                .max_height((ui.available_height() - 10.).max(1.))
                .show(ui, |ui| {
            let mut count = 0;
            egui::Grid::new(("park-tiles",table))
                .num_columns(columns)
                .spacing([8., if table {2.} else {8.}])
                .min_col_width(width)
                .max_col_width(width)
                .show(ui, |ui| {
                    for (i, row) in visible_rows.into_iter().enumerate() {
                        let field = |key: &str| row[key].as_str().unwrap_or("—");
                        let serial = field("serial");
                        let tid = field("transport");
                        let local = droidhub_core::pilot_usb::local(serial);
                        let ready = allowed && ready_rows.get(serial).is_some_and(|t| t == tid);
                        let alias = org.alias(serial);
                        let model = field("model");
                        let name = if alias.is_empty() && model == "—" {
                            serial.to_owned()
                        } else if alias.is_empty() {
                            model.into()
                        } else if alias == model || model == "—" {
                            alias
                        } else {
                            format!("{alias} ({model})")
                        };
                        count += 1;
                        let (status, color) = label(row);
                        let status = match field("status") {
                            "unauthorized" => "Нет допуска",
                            _ => status,
                        };
                        let mut checked =
                            self.selected.contains_key(serial) || self.marks.checked(serial);
                        if table {
                            let state = match status {
                                "Готов" => if inventory.charge(serial).is_some() {"✓ Готов · USB + Hub"} else {"✓ Готов · USB"}.to_owned(),
                                "Нет связи" => "○ Нет связи".to_owned(),
                                _ => format!("! {status}"),
                            };
                            let (response, check) = park_table::Row {
                                name: &name, serial, status: &state, color, checked,
                                current: self.current_row == Some(keys[i]),
                                charge: &self.marks.charge(serial, tid, inventory.charge(serial)),
                                seen: self.marks.seen_at(serial),
                            }.show(ui, width, keys[i]);
                            if local && (toggle == Some(i) || (check && response.clicked() && !response.double_clicked())) {
                                self.marks.mark(&mut self.selected,serial,ready_rows.get(serial),!checked);
                            }
                            if response.clicked() || focus == Some(i) {
                                response.request_focus();
                                self.current_row = Some(keys[i]);
                                if local { self.card = Some(card::Card::new(row)); }
                            }
                            if keyboard_target == Some(i) { ui.scroll_to_rect(response.rect, None); }
                            if response.has_focus() {
                                ui.memory_mut(|m| m.set_focus_lock_filter(keys[i], egui::EventFilter {
                                    vertical_arrows: true, horizontal_arrows: true, ..Default::default()
                                }));
                            }
                            if fresh && ready && (open == Some(i) || (!check && response.double_clicked())) {
                                self.card = None;
                                self.opening.embed(vec![(serial.to_owned(), tid.to_owned())]);
                                self.page = 4;
                            }
                            ui.end_row();
                            continue;
                        }
                        egui::Frame::new()
                            .inner_margin(8)
                            .corner_radius(9)
                            .fill(if checked {
                                ui.visuals().selection.bg_fill
                            } else {
                                Color32::from_gray(36)
                            })
                            .show(ui, |ui| {
                                ui.set_width(148.);
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y=3.;
                                    let hub=inventory.charge(serial);
                                    let battery=self.marks.charge_value(serial,tid,hub);
                                    let title=ui.horizontal(|ui|{
                                        let width=if battery.is_some(){100.}else{148.};
                                        let color = if field("status") == "ready" { Color32::from_gray(236) } else { Color32::from_gray(158) };
                                        let title=ui.allocate_ui_with_layout(egui::vec2(width,20.),egui::Layout::left_to_right(egui::Align::Center),|ui|{
                                            ui.add(egui::Label::new(RichText::new(&name).font(chrome::bold(ui,15.)).color(color)).truncate().sense(egui::Sense::click()))
                                        }).inner.on_hover_text(format!("{name} · {serial}"));
                                        if let Some((level,stale))=battery{
                                            let color=match level{_ if stale=>Color32::GRAY,0..=15=>Color32::LIGHT_RED,16..=30=>Color32::GOLD,_=>Color32::LIGHT_GRAY};
                                            ui.label(RichText::new(format!("{level}%")).small().color(color)).on_hover_text(self.marks.charge(serial,tid,hub));
                                        }
                                        title
                                    }).inner;
                                    let (check_changed,header)=ui.horizontal(|ui|{
                                        ui.spacing_mut().item_spacing.x=3.;
                                        ui.visuals_mut().widgets.inactive.corner_radius=3.into();
                                        ui.visuals_mut().widgets.inactive.bg_stroke=egui::Stroke::new(1_f32,Color32::from_gray(86));
                                        let changed=ui.add_enabled(local,egui::Checkbox::without_text(&mut checked)).changed();
                                        if row["usb"].is_string() && row["missing"]!=true{
                                            ui.label(RichText::new(" USB ").font(chrome::bold(ui,10.)).background_color(Color32::from_gray(50)));
                                        }
                                        inventory.linked(ui,serial);
                                        let width=ui.available_width().max(1.);
                                        let (header,_)=ui.allocate_exact_size(egui::vec2(width,20.),egui::Sense::hover());
                                        (changed,header)
                                    }).inner;
                                    if local && (check_changed || toggle == Some(i)) {
                                        if !check_changed {
                                            checked = !checked;
                                        }
                                        self.marks.mark(
                                            &mut self.selected,
                                            serial,
                                            ready_rows.get(serial),
                                            checked,
                                        );
                                        focus = Some(i);
                                    }
                                    let (rect, _) = ui.allocate_exact_size(
                                        egui::vec2(148., 296.),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().rect_filled(rect, 0., Color32::from_gray(20));
                                    ui.painter().rect_stroke(rect, 0., egui::Stroke::new(1_f32,Color32::from_gray(52)),egui::StrokeKind::Inside);
                                    let mut preview =
                                        ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(
                                            egui::Layout::top_down(egui::Align::Center).with_main_align(egui::Align::Center),
                                        ));
                                    preview.set_clip_rect(rect.intersect(ui.clip_rect()));
                                    let source=if ready{
                                        candidates.add(serial,tid,checked,ui.is_rect_visible(rect.expand2(egui::vec2(8.,38.))));
                                        self.thumbnails.tile(&mut preview,serial,tid)
                                    }else{None};
                                    if preview.min_rect().height() < 1. {
                                        let hint=match field("status") {
                                            "ready" => "Нет кадра",
                                            _ if row["missing"]==true => "Нет связи",
                                            "unauthorized" => "Разблокируйте\nустройство и\nразрешите\nотладку по USB",
                                            _ => "Не готов",
                                        };
                                        let lines=hint.lines().count() as f32;
                                        for (i,line) in hint.lines().enumerate(){
                                            let point=rect.center()+egui::vec2(0.,(i as f32-(lines-1.)/2.)*15.);
                                            ui.painter().text(point,egui::Align2::CENTER_CENTER,line,egui::FontId::proportional(14.),ui.visuals().weak_text_color());
                                        }

                                    }
                                    let response = ui
                                        .interact(rect, keys[i], egui::Sense::click())
                                        .on_hover_text(format!(
                                            "{name} · {serial}\nUSB {} · ID {tid}",
                                            field("usb")
                                        ));
                                    if response.clicked() || title.clicked() || focus == Some(i) {
                                        response.request_focus();
                                        self.current_row = Some(keys[i]);
                                        if local {
                                            self.card = Some(card::Card::new(row));
                                        }
                                        ui.ctx().request_repaint();
                                    }
                                    if keyboard_target == Some(i) {
                                        ui.scroll_to_rect(title.rect.union(header), None);
                                    }
                                    if response.has_focus() {
                                        ui.memory_mut(|m| {
                                            m.set_focus_lock_filter(
                                                keys[i],
                                                egui::EventFilter {
                                                    vertical_arrows: true,
                                                    horizontal_arrows: true,
                                                    ..Default::default()
                                                },
                                            )
                                        });
                                    }
                                    if response.has_focus() || (self.card.is_some() && self.current_row == Some(keys[i])) {
                                        ui.painter().rect_stroke(
                                            response.rect,
                                            4.,
                                            ui.visuals().selection.stroke,
                                            egui::StrokeKind::Inside,
                                        );
                                    }
                                    let screen=response.double_clicked() || title.double_clicked() || open==Some(i);
                                    let state=source.unwrap_or(status);
                                    let color=if checked && ready {Color32::from_rgb(100,161,255)}else{color};
                                    let font=egui::FontId::proportional(12.);

                                    let clipped=ui.painter().with_clip_rect(header.intersect(ui.clip_rect()));
                                    clipped.circle_filled(header.left_center()+egui::vec2(4.,0.),2.5,color);
                                    clipped.text(header.left_center()+egui::vec2(10.,0.),egui::Align2::LEFT_CENTER,state,font,color);
                                    ui.interact(header,keys[i].with("status"),egui::Sense::hover()).on_hover_text(format!("{state} · {}",self.marks.seen_at(serial)));
                                    if fresh && ready && screen {
                                        self.card=None;
                                        self.opening.embed(vec![(serial.to_owned(),tid.to_owned())]);
                                        self.page = 4;
                                    }
                                });
                            });
                        if (i + 1) % columns == 0 {
                            ui.end_row();
                        }
                    }
                });
            if self.filter != ParkFilter::Ready {
                count +=
                    inventory.show_extra(ui, org, &query, self.filter == ParkFilter::Attention);
            }
            if count == 0 {
                let empty = self.rows.is_empty() && missing.is_empty() && !inventory.has_extra();
                chrome::empty_grid(ui, empty, grid_height);
            }
            });
        };
        if table {
            egui::ScrollArea::horizontal().id_salt("park-table-x").show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.;
                ui.set_width(width);
                park_table::header(ui, width);
                body(ui);
            });
        } else {
            body(ui);
        }
        if fresh && !table && self.page == 0 {
            self.thumbnails
                .update(&ctx, candidates, |s, t| self.screens.active(s, t));
        } else {
            self.thumbnails = Default::default();
        }
        if refresh {
            self.refresh(&ctx);
        }
    }
}

#[path = "droidhub/benchmark.rs"]
mod benchmark;
fn park_columns(width: f32) -> usize {
    ((width / 172.).floor() as usize).max(1)
}

#[test]
fn park_grid_matches_tk_slot_width() {
    for (width, count) in [(0., 1), (343., 1), (344., 2), (527., 3), (688., 4)] {
        assert_eq!(park_columns(width), count);
    }
}

fn app_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!(concat!(env!("OUT_DIR"), "/dock.png")))
        .expect("DroidHub application icon")
}

#[test]
fn dock_uses_droidhub_artwork() {
    let icon = app_icon();
    assert_eq!((icon.width, icon.height), (256, 256));
    assert_eq!(icon.rgba.len(), 256 * 256 * 4);
}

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
                    Err(std::fs::TryLockError::WouldBlock)
                        if login_launch || cfg!(feature = "mac-lab") =>
                    {
                        return Ok(())
                    }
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
            .with_icon(app_icon())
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

#[test]
fn park_grid_focus_and_marks_are_independent() {
    let ctx = egui::Context::default();
    chrome::theme(&ctx);
    let mut park = Park {
        demo: true,
        updated: Some(std::time::Instant::now()),
        organizer: Some(organizer::Organizer::new(None)),
        rows: vec![
            json!({"serial":"A","transport":"7","status":"ready","usb":"1","model":"Alpha"}),
            json!({"serial":"B","transport":"8","status":"ready","usb":"2","model":"Beta"}),
        ],
        ..Default::default()
    };
    let draw = |park: &mut Park, key: Option<egui::Key>, initial: bool| {
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(940., 540.),
            )),
            ..Default::default()
        };
        if let Some(key) = key {
            input.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            });
        }
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                if initial {
                    let id = ui.make_persistent_id(("phone-row", Some("A"), Some("7"), Some("1")));
                    ui.memory_mut(|m| m.request_focus(id));
                }
                park.content(ui, "Парк", false);
            });
        });
    };
    draw(&mut park, None, true);
    // egui installs the arrow-key focus lock on the repaint following focus.
    draw(&mut park, None, false);
    draw(&mut park, Some(egui::Key::ArrowRight), false);
    assert!(park.card.is_some());
    assert!(park.selected.is_empty());
    draw(&mut park, Some(egui::Key::Space), false);
    assert_eq!(park.selected, BTreeMap::from([("B".into(), "8".into())]));
    draw(&mut park, Some(egui::Key::ArrowLeft), false);
    assert_eq!(park.selected.get("B").unwrap(), "8");

    park.table_view = true;
    draw(&mut park, None, true);
    draw(&mut park, None, false);
    draw(&mut park, Some(egui::Key::ArrowDown), false);
    assert_eq!(park.selected.len(), 1);
    draw(&mut park, Some(egui::Key::Space), false);
    assert!(park.selected.is_empty());
    draw(&mut park, Some(egui::Key::PageUp), false);
    draw(&mut park, Some(egui::Key::Space), false);
    assert_eq!(park.selected.get("A").unwrap(), "7");
    park.search = "Beta".into();
    draw(&mut park, None, false);
    assert!(park.selected.is_empty());
    park.search.clear();
    park.table_view = false;
    draw(&mut park, None, false);
    assert_eq!(park.selected.get("A").unwrap(), "7");
    park.table_view = true;
    draw(&mut park, None, true);
    let mut next = park.rows.clone();
    next[0]["usb"] = json!("3");
    for expected in ["reconnecting", "ready"] {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(next.clone())).unwrap();
        park.pending = Some(rx);
        park.poll(&ctx);
        assert_eq!(park.rows[0]["status"], expected);
        draw(&mut park, Some(egui::Key::Space), false);
        assert!(park.selected.is_empty(), "old focus cannot select a replacement row");
    }
}

#[test]
fn reused_transport_on_other_usb_port_requires_fresh_inventory_and_reselection() {
    let mut park = Park::default();
    let ctx = egui::Context::default();
    park.rows = vec![json!({"serial":"A","usb":"1-2","transport":"7","status":"ready"})];
    park.selected.insert("A".into(), "7".into());
    let replugged = vec![json!({"serial":"A","usb":"1-3","transport":"7","status":"ready"})];
    for expected in ["reconnecting", "ready"] {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(replugged.clone())).unwrap();
        park.pending = Some(rx);
        park.poll(&ctx);
        assert_eq!(park.rows[0]["status"], expected);
        assert!(park.selected.is_empty());
    }
}
