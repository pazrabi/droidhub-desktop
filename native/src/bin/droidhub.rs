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
#[path = "droidhub/network_actions.rs"]
mod network_actions;
#[path = "droidhub/organizer.rs"]
mod organizer;
#[path = "droidhub/park_selection.rs"]
mod park_selection;
#[path = "droidhub/park_table.rs"]
mod park_table;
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
#[path = "droidhub/sample_plans.rs"]
mod sample_plans;
#[path = "droidhub/saved_plans.rs"]
mod saved_plans;
#[path = "droidhub/schedule_ui.rs"]
mod schedule_ui;
use droidhub_core::runner;
#[path = "droidhub/screen_open.rs"]
mod screen_open;
#[path = "droidhub/screens.rs"]
mod screens;
#[path = "droidhub/scripts.rs"]
mod scripts;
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
#[path = "droidhub/warmup_plans_ui.rs"]
mod warmup_plans_ui;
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
struct BgWarmupSync {
    auto_error: Option<String>,
    auto_blockers: BTreeMap<String, String>,
    dirty: bool,
}

struct BgWarmupHandle {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    sync: std::sync::Arc<std::sync::Mutex<BgWarmupSync>>,
}

struct WarmupScenarioSpec {
    id: &'static str,
    version: &'static str,
    plans_file: &'static str,
    label: &'static str,
    has_google_region: bool,
}

/// Central registry for all autonomous 24/7 scenarios managed by the background
/// daemon and Telegram bot. Any future warmup script added here automatically
/// runs while DroidHub is minimized/hidden, shares the 3-minute peer cooldown,
/// and responds to `/status`, `/pause`, `/resume`, `/stop`.
const AUTO_WARMUP_SCENARIOS: &[WarmupScenarioSpec] = &[
    WarmupScenarioSpec {
        id: "google_warmup",
        version: "1.3.0",
        plans_file: "google_warmup_plans.json",
        label: "Google",
        has_google_region: true,
    },
    WarmupScenarioSpec {
        id: "instagram_warmup",
        version: "1.0.0",
        plans_file: "instagram_warmup_plans.json",
        label: "Instagram",
        has_google_region: false,
    },
];

#[derive(Default)]
struct Park {
    scripts_tab: usize,
    scripts_catalog_filter: catalog::ModeFilter,
    desk: scripts::Desk,
    catalog_search: String,
    saved_plans: saved_plans::SavedPlans,
    warmup_plans: warmup_plans_ui::WarmupPlansPanel,
    bg_warmup: Option<BgWarmupHandle>,
    warmup_auto_poll: Option<Instant>,
    warmup_auto_pending: Option<mpsc::Receiver<(Option<String>, BTreeMap<String, String>)>>,
    tg_cmd_poll: Option<Instant>,
    tg_cmd_pending: Option<mpsc::Receiver<bool>>,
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
    samples: sample_plans::Plans,
    hub: hub::Hub,
    setup: setup::Setup,
    wizard: Option<setup::Wizard>,
    tools: tools::Tools,
    startup_adb: Option<tools::StartupAdb>,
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
    park_controls: bool,
    advanced_screens: bool,
    phone_launch_pending: bool,
    current_row: Option<egui::Id>,
    thumbnails: viewer::Thumbnails,
    pending: Option<mpsc::Receiver<io::Result<Vec<Value>>>>,
    updated: Option<Instant>,
    last_poll: Option<std::time::SystemTime>,
}

fn label(row: &Value) -> (&'static str, Color32) {
    match row["status"].as_str() {
        Some("ready") => ("Готов", crate::chrome::colors().good),
        Some("unauthorized") => ("Нужен доступ", crate::chrome::colors().warning),
        Some("conflict") => ("Конфликт", crate::chrome::colors().error),
        Some("reconnecting") => ("Переподключение", crate::chrome::colors().warning),
        Some("offline") => ("Нет связи", crate::chrome::colors().muted),
        _ => ("Не подтверждён", crate::chrome::colors().muted),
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
        self.warmup_auto_pending = None;
        self.warmup_auto_poll = None;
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
        // Consume once, even if a sleep/wake cycle discards this worker's reply.
        let startup_adb = self.startup_adb.take();
        thread::spawn(move || {
            let result = match path {
                None if demo => scan(true),
                None => tools::scan_local(startup_adb),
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
                "Список телефонов изменился. Проверьте выбор перед запуском.".into();
        }
        let interval = Duration::from_secs(2);
        if self.updated.is_none_or(|t| t.elapsed() >= interval) {
            self.refresh(ctx);
        }
        ctx.request_repaint_after(interval);
    }

    fn sync_background_warmup(&mut self) {
        let Some(handle) = &self.bg_warmup else {
            return;
        };
        let Ok(mut guard) = handle.sync.lock() else {
            return;
        };
        if !guard.dirty {
            return;
        }
        guard.dirty = false;
        let auto_error = guard.auto_error.clone();
        let auto_blockers = guard.auto_blockers.clone();
        drop(guard);
        self.warmup_plans.set_auto_blockers(auto_blockers);
        self.warmup_plans.set_auto_error(auto_error);
        self.warmup_plans.refresh();
    }

    fn poll_warmup_auto_dispatch(&mut self, ctx: &egui::Context, allowed: bool) {
        if self.bg_warmup.is_some() {
            return;
        }
        if let Some(rx) = &self.warmup_auto_pending {
            match rx.try_recv() {
                Ok((err, blockers)) => {
                    self.warmup_auto_pending = None;
                    self.warmup_plans.set_auto_blockers(blockers);
                    self.warmup_plans.set_auto_error(err);
                    self.warmup_plans.refresh();
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(_) => {
                    self.warmup_auto_pending = None;
                }
            }
        }
        if !allowed || self.actions.busy() {
            return;
        }
        if self
            .warmup_auto_poll
            .is_some_and(|t| t.elapsed() < Duration::from_secs(15))
        {
            return;
        }
        self.warmup_auto_poll = Some(Instant::now());

        let plans_path = droidhub_core::google_warmup_store::PlanStore::default_path();
        let ig_plans_path = plans_path.with_file_name("instagram_warmup_plans.json");
        if matches!(plans_path.try_exists(), Ok(false))
            && matches!(ig_plans_path.try_exists(), Ok(false))
        {
            self.warmup_plans.set_auto_error(None);
            self.warmup_plans.set_auto_blockers(BTreeMap::new());
            return;
        }

        let ready_devices: BTreeMap<String, String> = self
            .rows
            .iter()
            .filter_map(|row| {
                if row["status"].as_str() != Some("ready") {
                    return None;
                }
                let serial = row["serial"].as_str()?.to_owned();
                let transport = row["transport"].as_str()?.to_owned();
                Some((serial, transport))
            })
            .collect();
        let input_dir = droidhub_core::paths::storage_dir().join("device-input");
        let journal_path = runner::path();
        let (tx, rx) = mpsc::channel();
        self.warmup_auto_pending = Some(rx);
        let ui_ctx = ctx.clone();
        thread::spawn(move || {
            let reply =
                dispatch_due_warmup_plans(&plans_path, &journal_path, &input_dir, &ready_devices);
            let _ = tx.send(reply);
            ui_ctx.request_repaint();
        });
    }

    fn poll_telegram_commands(&mut self, ctx: &egui::Context, allowed: bool) {
        if self.bg_warmup.is_some() {
            return;
        }
        if let Some(rx) = &self.tg_cmd_pending {
            match rx.try_recv() {
                Ok(changed) => {
                    self.tg_cmd_pending = None;
                    if changed {
                        self.warmup_plans.refresh();
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(_) => {
                    self.tg_cmd_pending = None;
                }
            }
        }
        if !allowed {
            return;
        }
        if self
            .tg_cmd_poll
            .is_some_and(|t| t.elapsed() < Duration::from_secs(12))
        {
            return;
        }
        self.tg_cmd_poll = Some(Instant::now());
        let plans_path = droidhub_core::google_warmup_store::PlanStore::default_path();
        let state_path = droidhub_core::paths::storage_dir().join("telegram_poll_state.json");
        let journal_path = runner::path();
        let ready_devices: BTreeMap<String, String> = self
            .rows
            .iter()
            .filter_map(|row| {
                if row["status"].as_str() != Some("ready") {
                    return None;
                }
                Some((
                    row["serial"].as_str()?.to_owned(),
                    row["transport"].as_str()?.to_owned(),
                ))
            })
            .collect();
        let (tx, rx) = mpsc::channel();
        self.tg_cmd_pending = Some(rx);
        let ui_ctx = ctx.clone();
        thread::spawn(move || {
            let changed =
                process_telegram_commands(&plans_path, &journal_path, &state_path, &ready_devices);
            let _ = tx.send(changed);
            ui_ctx.request_repaint();
        });
    }
}

fn is_transient_warmup_error(code: Option<&str>) -> bool {
    matches!(
        code,
        Some(
            "NETWORK_UNVERIFIED"
                | "NETWORK_COUNTRY_MISMATCH"
                | "VPN_OFF"
                | "IP_PROBE_EMPTY"
                | "PROBE_FAILED"
                | "UI_DUMP_FAILED"
                | "TIMEOUT"
        )
    )
}

fn read_tg_offset(state_path: &std::path::Path) -> i64 {
    std::fs::read_to_string(state_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["last_update_id"].as_i64())
        .unwrap_or(0)
}

fn write_tg_offset(state_path: &std::path::Path, offset: i64) {
    if let Some(dir) = state_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let body = json!({ "last_update_id": offset }).to_string();
    let _ = std::fs::write(state_path, body);
}

fn match_plan_target<'a>(
    plans: &'a [droidhub_core::google_warmup_store::PlanRecord],
    target: Option<&str>,
) -> Vec<&'a droidhub_core::google_warmup_store::PlanRecord> {
    let Some(raw) = target.map(str::trim).filter(|s| !s.is_empty()) else {
        return plans.iter().collect();
    };
    let needle = raw.to_ascii_lowercase();
    plans
        .iter()
        .filter(|p| {
            p.region.eq_ignore_ascii_case(raw)
                || p.device_id.to_ascii_lowercase().contains(&needle)
                || p.account_entry_id.to_ascii_lowercase().starts_with(&needle)
        })
        .collect()
}

fn cancel_live_runs_for_plans(
    journal_path: &std::path::Path,
    scenario: &str,
    matched: &[&droidhub_core::google_warmup_store::PlanRecord],
) -> usize {
    if matched.is_empty() {
        return 0;
    }
    let owned: Vec<_> = matched.iter().map(|p| (*p).clone()).collect();
    let Ok(statuses) = warmup_plans_ui::read_statuses_for_scenario(journal_path, scenario, &owned)
    else {
        return 0;
    };
    let mut cancelled = 0usize;
    for st in statuses {
        if let Some(run_id) = st.live_run_id() {
            if runner::handle(&json!({"op": "cancel", "run_id": run_id})).is_ok() {
                cancelled += 1;
            }
        }
    }
    cancelled
}

fn format_tg_status_line(
    label: &str,
    p: &droidhub_core::google_warmup_store::PlanRecord,
    show_region_status: bool,
) -> String {
    let mode = if p.run_mode == "continuous" {
        "24/7"
    } else {
        "гибрид"
    };
    let state = if p.paused || p.status == "paused" {
        "пауза"
    } else if p.pause_after {
        "пауза после волны"
    } else {
        "активен"
    };
    let act = if p.current_activity.trim().is_empty() {
        "—"
    } else {
        p.current_activity.as_str()
    };
    if show_region_status {
        let reg = if p.region_status.detected_code.is_empty() {
            "?".to_owned()
        } else {
            format!(
                "{}{}",
                p.region_status.detected_code,
                if p.region_status.matches_target {
                    "✅"
                } else {
                    "⚠️"
                }
            )
        };
        format!(
            "• {label} {} ({mode}, {state}) День {}/{} · регион {reg}\n  {act}",
            p.region, p.completed_days, p.target_days
        )
    } else {
        format!(
            "• {label} {} ({mode}, {state}) День {}/{}\n  {act}",
            p.region, p.completed_days, p.target_days
        )
    }
}

fn process_telegram_commands(
    plans_path: &std::path::Path,
    journal_path: &std::path::Path,
    state_path: &std::path::Path,
    ready_devices: &BTreeMap<String, String>,
) -> bool {
    use droidhub_core::telegram::BotCommand;
    let offset = read_tg_offset(state_path);
    let Ok((next_offset, commands)) = droidhub_core::telegram::poll_commands(offset) else {
        return false;
    };
    if next_offset > offset {
        write_tg_offset(state_path, next_offset);
    }
    if commands.is_empty() {
        return false;
    }
    let stores: Vec<(
        &WarmupScenarioSpec,
        droidhub_core::google_warmup_store::PlanStore,
    )> = AUTO_WARMUP_SCENARIOS
        .iter()
        .map(|spec| {
            let store = droidhub_core::google_warmup_store::PlanStore::new(
                plans_path.with_file_name(spec.plans_file),
            );
            (spec, store)
        })
        .collect();
    let mut changed = false;
    for cmd in commands {
        let snapshots: Vec<_> = stores
            .iter()
            .map(|(spec, store)| (*spec, store, store.unfinished().unwrap_or_default()))
            .collect();
        match cmd {
            BotCommand::Help => {
                let labels: Vec<&str> = AUTO_WARMUP_SCENARIOS.iter().map(|s| s.label).collect();
                droidhub_core::telegram::send(&format!(
                    "Команды управления:\n/status — статус планов ({})\n/pause [DE|serial] — пауза\n/resume [DE|serial] — продолжить\n/stop [DE|serial] — завершить план\n/region [DE|serial] — проверка региона Google",
                    labels.join(" + ")
                ));
            }
            BotCommand::Status => {
                let mut lines = Vec::new();
                for (spec, _, plans) in &snapshots {
                    for p in plans {
                        lines.push(format_tg_status_line(spec.label, p, spec.has_google_region));
                    }
                }
                if lines.is_empty() {
                    droidhub_core::telegram::send("Активных планов прогрева сейчас нет.");
                } else {
                    droidhub_core::telegram::send(&lines.join("\n"));
                }
            }
            BotCommand::Pause(target) => {
                let mut total_matched = 0usize;
                let mut stopped_live = 0usize;
                for (spec, store, plans) in &snapshots {
                    let matched = match_plan_target(plans, target.as_deref());
                    if matched.is_empty() {
                        continue;
                    }
                    total_matched += matched.len();
                    stopped_live += cancel_live_runs_for_plans(journal_path, spec.id, &matched);
                    for p in matched {
                        if store.set_paused(&p.account_entry_id, true).is_ok() {
                            let _ = store.set_activity(
                                &p.account_entry_id,
                                "На паузе (Telegram)",
                                None,
                                Some("tg"),
                                Some("Поставлен на паузу через Telegram"),
                            );
                            changed = true;
                        }
                    }
                }
                if total_matched == 0 {
                    droidhub_core::telegram::send("Подходящий активный план не найден.");
                } else {
                    let msg = if stopped_live > 0 {
                        "⏸ Останавливаю текущую волну и ставлю на паузу."
                    } else {
                        "⏸ Поставлено на паузу."
                    };
                    droidhub_core::telegram::notify_desktop(msg);
                    droidhub_core::telegram::send(msg);
                }
            }
            BotCommand::Resume(target) => {
                let mut total_matched = 0usize;
                for (_, store, plans) in &snapshots {
                    let matched = match_plan_target(plans, target.as_deref());
                    if matched.is_empty() {
                        continue;
                    }
                    total_matched += matched.len();
                    for p in matched {
                        if store.set_paused(&p.account_entry_id, false).is_ok() {
                            let _ = store.clear_auto_retry(&p.account_entry_id);
                            let _ = store.set_activity(
                                &p.account_entry_id,
                                "Возобновлён (Telegram)",
                                Some(""),
                                Some("tg"),
                                Some("Возобновлён через Telegram"),
                            );
                            changed = true;
                        }
                    }
                }
                if total_matched == 0 {
                    droidhub_core::telegram::send("Подходящий план не найден.");
                } else {
                    droidhub_core::telegram::notify_desktop("▶️ Прогрев возобновлён (Telegram).");
                    droidhub_core::telegram::send("▶️ Прогрев возобновлён.");
                }
            }
            BotCommand::Cancel(target) => {
                let matched_groups: Vec<_> = snapshots
                    .iter()
                    .map(|(spec, store, plans)| {
                        (*spec, *store, match_plan_target(plans, target.as_deref()))
                    })
                    .collect();
                let total_matched: usize = matched_groups.iter().map(|(_, _, m)| m.len()).sum();
                if total_matched == 0 {
                    droidhub_core::telegram::send("Подходящий активный план не найден.");
                } else if target.is_none() && total_matched > 1 {
                    droidhub_core::telegram::send(
                        "Найдено несколько планов. Укажите регион или serial: /stop DE",
                    );
                } else {
                    let mut stopped_live = 0usize;
                    for (spec, store, matched) in matched_groups {
                        if matched.is_empty() {
                            continue;
                        }
                        stopped_live += cancel_live_runs_for_plans(journal_path, spec.id, &matched);
                        for p in matched {
                            if store.cancel_plan(&p.account_entry_id).is_ok() {
                                let _ = store.set_activity(
                                    &p.account_entry_id,
                                    "Остановлен (Telegram)",
                                    Some(""),
                                    Some("tg"),
                                    Some("Завершён через Telegram"),
                                );
                                changed = true;
                            }
                        }
                    }
                    let msg = if stopped_live > 0 {
                        "🛑 Останавливаю текущую волну и завершаю план."
                    } else {
                        "🛑 План прогрева завершён."
                    };
                    droidhub_core::telegram::notify_desktop(msg);
                    droidhub_core::telegram::send(msg);
                }
            }
            BotCommand::CheckRegion(target) => {
                let Some((_, _, google_plans)) =
                    snapshots.iter().find(|(spec, _, _)| spec.has_google_region)
                else {
                    droidhub_core::telegram::send("Подходящий план Google не найден.");
                    continue;
                };
                let matched = match_plan_target(google_plans, target.as_deref());
                let Some(plan) = matched.first() else {
                    droidhub_core::telegram::send("Подходящий план Google не найден.");
                    continue;
                };
                let Some(tid) = ready_devices.get(&plan.device_id) else {
                    let known = if plan.region_status.detected_code.is_empty() {
                        "не проверялся".to_owned()
                    } else {
                        plan.region_status.detected_code.clone()
                    };
                    droidhub_core::telegram::send(&format!(
                        "Телефон {} не подключён по USB. Последний регион Google: {known}.",
                        plan.device_id
                    ));
                    continue;
                };
                let plan_req = json!({
                    "op": "plan",
                    "scenario": "google_region_check",
                    "version": "1.0.0",
                    "params": {
                        "account_entry_id": plan.account_entry_id,
                        "region": plan.region,
                        "submit_appeal": false,
                        "tg_notify": true,
                    },
                    "bindings": { &plan.device_id: tid },
                });
                match runner::handle(&plan_req) {
                    Ok(planned) if planned["instance"].is_string() => {
                        let mut start_req = plan_req;
                        start_req["instance"] = planned["instance"].clone();
                        start_req["op"] = json!("start");
                        start_req["request_id"] = json!(format!(
                            "tg-region-{}-{}",
                            std::process::id(),
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_nanos()
                        ));
                        let _ = runner::handle(&start_req);
                        droidhub_core::telegram::send(&format!(
                            "🔎 Запущена проверка региона {} на {}.",
                            plan.region, plan.device_id
                        ));
                    }
                    _ => {
                        droidhub_core::telegram::send(
                            "Не удалось запустить проверку региона (занято или ошибка USB).",
                        );
                    }
                }
            }
        }
    }
    changed
}

const APP_SWITCH_COOLDOWN_SECS: i64 = 3 * 60;

fn recent_wave_devices(
    plans: &[droidhub_core::google_warmup_store::PlanRecord],
    now_utc: chrono::DateTime<chrono::Utc>,
    cooldown_secs: i64,
) -> std::collections::BTreeSet<String> {
    plans
        .iter()
        .filter(|p| {
            droidhub_core::google_warmup_store::timestamp_rfc3339_utc(&p.last_session_at)
                .is_some_and(|at| (now_utc - at).num_seconds() < cooldown_secs)
        })
        .map(|p| p.device_id.clone())
        .collect()
}

fn pick_due_warmup_plan(
    store: &droidhub_core::google_warmup_store::PlanStore,
    scenario: &str,
    journal_path: &std::path::Path,
    input_dir: &std::path::Path,
    ready_devices: &BTreeMap<String, String>,
    cooldown_devices: &std::collections::BTreeSet<String>,
    blockers: &mut BTreeMap<String, String>,
) -> Result<Option<(droidhub_core::google_warmup_store::PlanRecord, String)>, String> {
    let due = store.due_plans(None, None)?;
    if due.is_empty() {
        return Ok(None);
    }
    let statuses = warmup_plans_ui::read_statuses_for_scenario(journal_path, scenario, &due)
        .map_err(|_| {
            "Не удалось проверить журнал. Автозапуск приостановлен до повторной проверки."
                .to_owned()
        })?;
    let mut chosen: Option<(droidhub_core::google_warmup_store::PlanRecord, String)> = None;
    for (plan, status) in due.into_iter().zip(statuses) {
        if status.is_live() {
            continue;
        }
        if cooldown_devices.contains(&plan.device_id) {
            continue;
        }
        if status.failed_today(chrono::Local::now().date_naive()) {
            let code = status.finished_code();
            if plan.run_mode == "continuous" && is_transient_warmup_error(code) {
                let today_local = chrono::Local::now()
                    .date_naive()
                    .format("%Y-%m-%d")
                    .to_string();
                let armed_retry_at = if plan.auto_retry_count > 0
                    && plan.auto_retry_date == today_local
                    && !plan.auto_retry_after.trim().is_empty()
                {
                    droidhub_core::google_warmup_store::timestamp_rfc3339_utc(
                        &plan.auto_retry_after,
                    )
                } else {
                    None
                };
                // Only arm a new backoff when there is no armed retry yet OR a newer
                // failure occurred after the previous retry slot elapsed.
                // Otherwise fall through so the dispatcher actually executes the retry!
                let failed_after_retry = match (status.finished_at_utc(), armed_retry_at) {
                    (Some(failed_at), Some(retry_at)) => failed_at > retry_at,
                    (_, None) => true,
                    (None, Some(_)) => false,
                };
                if failed_after_retry {
                    match store.record_auto_retry(&plan.account_entry_id, None) {
                        Ok(Some(updated)) => {
                            blockers
                                .entry(plan.account_entry_id.clone())
                                .or_insert_with(|| {
                                    format!(
                                        "Временный сбой ({}). Автоповтор {}/3.",
                                        code.unwrap_or("сети"),
                                        updated.auto_retry_count
                                    )
                                });
                            continue;
                        }
                        Ok(None) => {
                            blockers
                                .entry(plan.account_entry_id.clone())
                                .or_insert_with(|| {
                                    "После 3 автоповторов сегодня — только вручную".into()
                                });
                            continue;
                        }
                        Err(_) => {
                            blockers
                                .entry(plan.account_entry_id.clone())
                                .or_insert_with(|| {
                                    "После ошибки сегодня повтор возможен только вручную".into()
                                });
                            continue;
                        }
                    }
                }
            } else {
                blockers
                    .entry(plan.account_entry_id.clone())
                    .or_insert_with(|| {
                        "После ошибки сегодня повтор возможен только вручную".into()
                    });
                continue;
            }
        }
        let Some(transport) = ready_devices.get(&plan.device_id) else {
            blockers
                .entry(plan.account_entry_id.clone())
                .or_insert_with(|| warmup_plans_ui::USB_BLOCKER.into());
            continue;
        };
        if !matches!(
            droidhub_core::input::pending(input_dir, &plan.device_id),
            Ok(None)
        ) {
            blockers
                .entry(plan.account_entry_id.clone())
                .or_insert_with(|| "Проверьте незавершённое действие на телефоне".into());
            continue;
        }
        if chosen.is_none() {
            chosen = Some((plan, transport.clone()));
        }
    }
    Ok(chosen)
}

fn check_new_failed_runs_and_alert(
    plans_path: &std::path::Path,
    journal_path: &std::path::Path,
    alerted: &mut std::collections::HashSet<String>,
    seed_only: bool,
) {
    for spec in AUTO_WARMUP_SCENARIOS {
        let store = droidhub_core::google_warmup_store::PlanStore::new(
            plans_path.with_file_name(spec.plans_file),
        );
        let Ok(plans) = store.unfinished() else {
            continue;
        };
        if plans.is_empty() {
            continue;
        }
        let Ok(statuses) =
            warmup_plans_ui::read_statuses_for_scenario(journal_path, spec.id, &plans)
        else {
            continue;
        };
        for (plan, st) in plans.iter().zip(statuses) {
            if !st.needs_attention() {
                continue;
            }
            let Some(run_id) = st.finished_run_id() else {
                continue;
            };
            if !alerted.insert(run_id.to_owned()) || seed_only {
                continue;
            }
            let code = st.finished_code().unwrap_or("UNKNOWN");
            // Warmup scenarios already send their own Telegram/macOS alert for these codes.
            // Only alert here for runner/USB failures that exit before the scenario can notify.
            if matches!(
                code,
                "NETWORK_COUNTRY_MISMATCH"
                    | "NETWORK_UNVERIFIED"
                    | "VPN_OFF"
                    | "IP_PROBE_EMPTY"
                    | "IG_CHECKPOINT_REQUIRED"
                    | "IG_ACTION_BLOCKED"
                    | "IG_AUTH_REQUIRED"
                    | "APP_NOT_INSTALLED"
                    | "SCREEN_LOCKED"
                    | "ENV_MISMATCH"
            ) {
                continue;
            }
            let reason = history::explanation(code);
            let msg = format!(
                "⚠️ {} ({}) прерван на {}: {reason} ({code})",
                spec.label, plan.region, plan.device_id
            );
            droidhub_core::telegram::notify_all(&msg, plan.tg_notify);
        }
    }
}

fn write_daemon_heartbeat(
    tick: u64,
    ready_count: usize,
    busy_count: usize,
    last_error: Option<&str>,
) {
    let path = droidhub_core::paths::storage_dir().join("background_daemon_status.json");
    let body = json!({
        "tick": tick,
        "updated_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "ready_devices": ready_count,
        "busy_devices": busy_count,
        "last_error": last_error,
    })
    .to_string();
    let _ = std::fs::write(path, body);
}

fn spawn_background_warmup_daemon(ui_ctx: egui::Context) -> BgWarmupHandle {
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sync = std::sync::Arc::new(std::sync::Mutex::new(BgWarmupSync::default()));
    let stop_worker = stop.clone();
    let sync_worker = sync.clone();
    let _ = thread::Builder::new()
        .name("warmup-bg-daemon".into())
        .spawn(move || {
            let mut last_tick = Instant::now();
            let mut tick = 0u64;
            let mut alerted_runs = std::collections::HashSet::new();
            let mut seeded = false;
            while !stop_worker.load(std::sync::atomic::Ordering::Acquire) {
                // Sleep in 1s chunks so app exit stops promptly.
                for _ in 0..15 {
                    if stop_worker.load(std::sync::atomic::Ordering::Acquire) {
                        return;
                    }
                    thread::sleep(Duration::from_secs(1));
                }
                if stop_worker.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                let gap = last_tick.elapsed();
                last_tick = Instant::now();
                // If the Mac just woke from sleep, wait one cycle for USB/ADB to settle.
                if gap > Duration::from_secs(60) {
                    continue;
                }
                tick = tick.saturating_add(1);

                let plans_path = droidhub_core::google_warmup_store::PlanStore::default_path();
                let any_plan_exists = AUTO_WARMUP_SCENARIOS.iter().any(|spec| {
                    matches!(
                        plans_path.with_file_name(spec.plans_file).try_exists(),
                        Ok(true)
                    )
                });
                let ready_devices: BTreeMap<String, String> = if any_plan_exists {
                    tools::scan_local(None)
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|row| {
                            if row["status"].as_str() != Some("ready") {
                                return None;
                            }
                            Some((
                                row["serial"].as_str()?.to_owned(),
                                row["transport"].as_str()?.to_owned(),
                            ))
                        })
                        .collect()
                } else {
                    BTreeMap::new()
                };

                let journal_path = runner::path();
                let input_dir = droidhub_core::paths::storage_dir().join("device-input");
                let state_path =
                    droidhub_core::paths::storage_dir().join("telegram_poll_state.json");

                if any_plan_exists {
                    check_new_failed_runs_and_alert(
                        &plans_path,
                        &journal_path,
                        &mut alerted_runs,
                        !seeded,
                    );
                    seeded = true;
                }

                let tg_changed = process_telegram_commands(
                    &plans_path,
                    &journal_path,
                    &state_path,
                    &ready_devices,
                );
                let (auto_error, auto_blockers) = if any_plan_exists {
                    dispatch_due_warmup_plans(
                        &plans_path,
                        &journal_path,
                        &input_dir,
                        &ready_devices,
                    )
                } else {
                    (None, BTreeMap::new())
                };
                let busy_count = if any_plan_exists {
                    collect_live_busy_devices(&plans_path, &journal_path).len()
                } else {
                    0
                };
                write_daemon_heartbeat(
                    tick,
                    ready_devices.len(),
                    busy_count,
                    auto_error.as_deref(),
                );
                let mut should_repaint = tg_changed;
                if let Ok(mut guard) = sync_worker.lock() {
                    if guard.auto_error != auto_error || guard.auto_blockers != auto_blockers {
                        guard.auto_error = auto_error;
                        guard.auto_blockers = auto_blockers;
                        guard.dirty = true;
                        should_repaint = true;
                    } else if tg_changed {
                        guard.dirty = true;
                    }
                }
                if should_repaint {
                    ui_ctx.request_repaint();
                }
            }
        });
    BgWarmupHandle { stop, sync }
}

fn collect_live_busy_devices(
    plans_path: &std::path::Path,
    journal_path: &std::path::Path,
) -> std::collections::BTreeSet<String> {
    let mut busy = std::collections::BTreeSet::new();
    for spec in AUTO_WARMUP_SCENARIOS {
        let store = droidhub_core::google_warmup_store::PlanStore::new(
            plans_path.with_file_name(spec.plans_file),
        );
        let Ok(plans) = store.unfinished() else {
            continue;
        };
        if plans.is_empty() {
            continue;
        }
        let Ok(statuses) =
            warmup_plans_ui::read_statuses_for_scenario(journal_path, spec.id, &plans)
        else {
            continue;
        };
        for (plan, st) in plans.iter().zip(statuses) {
            if st.is_live() {
                busy.insert(plan.device_id.clone());
            }
        }
    }
    busy
}

fn dispatch_due_warmup_plans(
    plans_path: &std::path::Path,
    journal_path: &std::path::Path,
    input_dir: &std::path::Path,
    ready_devices: &BTreeMap<String, String>,
) -> (Option<String>, BTreeMap<String, String>) {
    let now_utc = chrono::Utc::now();
    let busy_devices = collect_live_busy_devices(plans_path, journal_path);
    let entries: Vec<(
        &WarmupScenarioSpec,
        std::path::PathBuf,
        droidhub_core::google_warmup_store::PlanStore,
        Vec<droidhub_core::google_warmup_store::PlanRecord>,
    )> = AUTO_WARMUP_SCENARIOS
        .iter()
        .map(|spec| {
            let path = plans_path.with_file_name(spec.plans_file);
            let store = droidhub_core::google_warmup_store::PlanStore::new(path.clone());
            let unfinished = store.unfinished().unwrap_or_default();
            (spec, path, store, unfinished)
        })
        .collect();

    let mut blockers = BTreeMap::new();
    let mut selected: Option<(
        &WarmupScenarioSpec,
        &droidhub_core::google_warmup_store::PlanStore,
        droidhub_core::google_warmup_store::PlanRecord,
        String,
    )> = None;

    for (idx, (spec, path, store, _)) in entries.iter().enumerate() {
        if selected.is_some() {
            break;
        }
        if matches!(path.try_exists(), Ok(false)) {
            continue;
        }
        // Block any device that either already has a live run in ANY scenario
        // or finished another scenario within the 3-minute app-switch buffer.
        let mut blocked_devices = busy_devices.clone();
        for (other_idx, (_, _, _, other_unfinished)) in entries.iter().enumerate() {
            if other_idx == idx {
                continue;
            }
            blocked_devices.extend(recent_wave_devices(
                other_unfinished,
                now_utc,
                APP_SWITCH_COOLDOWN_SECS,
            ));
        }
        match pick_due_warmup_plan(
            store,
            spec.id,
            journal_path,
            input_dir,
            ready_devices,
            &blocked_devices,
            &mut blockers,
        ) {
            Ok(Some((plan, transport))) => {
                selected = Some((spec, store, plan, transport));
            }
            Ok(None) => {}
            Err(err) => return (Some(err), blockers),
        }
    }

    let Some((spec, store, plan, transport)) = selected else {
        return (None, blockers);
    };

    let plan_req = if spec.id == "google_warmup" {
        json!({
            "op": "plan",
            "scenario": spec.id,
            "version": spec.version,
            "params": {
                "run_mode": plan.run_mode,
                "account_entry_id": plan.account_entry_id,
                "region": plan.region,
                "target_days": plan.target_days,
                "auth_route": plan.auth_route,
                "strict_env": plan.strict_env,
                "force_session": false,
                "tg_notify": plan.tg_notify,
            },
            "bindings": {
                &plan.device_id: transport,
            },
        })
    } else {
        json!({
            "op": "plan",
            "scenario": spec.id,
            "version": spec.version,
            "params": {
                "run_mode": plan.run_mode,
                "account_entry_id": plan.account_entry_id,
                "region": plan.region,
                "target_days": plan.target_days,
                "force_session": false,
                "tg_notify": plan.tg_notify,
            },
            "bindings": {
                &plan.device_id: transport,
            },
        })
    };
    match runner::handle(&plan_req) {
        Ok(planned) if planned["instance"].is_string() => {
            let mut start_req = plan_req;
            start_req["instance"] = planned["instance"].clone();
            start_req["op"] = json!("start");
            start_req["request_id"] = json!(format!(
                "auto-warmup-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            if !matches!(store.due_plans(None, None), Ok(fresh) if fresh.contains(&plan)) {
                return (None, blockers);
            }
            match runner::handle(&start_req) {
                Ok(ans) if ans["error"].as_str().is_some() => (
                    Some(ans["error"].as_str().unwrap_or_default().to_owned()),
                    blockers,
                ),
                Ok(_) => (None, blockers),
                Err(err) => (Some(err.to_string()), blockers),
            }
        }
        Ok(ans) => (ans["error"].as_str().map(str::to_owned), blockers),
        Err(err) => (Some(err.to_string()), blockers),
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

#[cfg(test)]
fn make_test_plan_record(
    device_id: &str,
    last_session_at: String,
    current_activity: &str,
) -> droidhub_core::google_warmup_store::PlanRecord {
    droidhub_core::google_warmup_store::PlanRecord {
        account_entry_id: "0123456789abcdef0123456789abcdef".into(),
        region: "DE".into(),
        device_id: device_id.to_owned(),
        target_days: 7,
        auth_route: "app".into(),
        strict_env: false,
        tg_notify: true,
        auto_continue: true,
        paused: false,
        pause_after: false,
        daily_time: String::new(),
        next_session_at: String::new(),
        completed_days: 2,
        last_session_date: String::new(),
        last_session_at,
        status: "running".into(),
        history: Vec::new(),
        region_status: droidhub_core::google_warmup_store::GoogleRegionStatus::default(),
        region_history: Vec::new(),
        used_topics: Vec::new(),
        auto_retry_count: 0,
        auto_retry_date: String::new(),
        auto_retry_after: String::new(),
        run_mode: "continuous".into(),
        current_activity: current_activity.to_owned(),
        activity_updated_at: String::new(),
        next_wave_at: String::new(),
        waves_today: 0,
        waves_date: String::new(),
        action_log: Vec::new(),
    }
}

#[test]
fn recent_wave_devices_enforces_three_minute_app_switch_buffer() {
    let now = chrono::Utc::now();
    let recent =
        (now - chrono::Duration::seconds(90)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let old =
        (now - chrono::Duration::seconds(240)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let devices = recent_wave_devices(
        &[
            make_test_plan_record("DEV_RECENT", recent, ""),
            make_test_plan_record("DEV_OLD", old, ""),
        ],
        now,
        APP_SWITCH_COOLDOWN_SECS,
    );
    assert!(devices.contains("DEV_RECENT"));
    assert!(!devices.contains("DEV_OLD"));
}

#[test]
fn telegram_status_line_labels_platform_and_omits_google_region_for_instagram() {
    let plan = make_test_plan_record("DEV_1", String::new(), "Reels · день 3");
    let g_line = format_tg_status_line("Google", &plan, true);
    assert!(g_line.contains("Google DE") && g_line.contains("регион"));
    let ig_line = format_tg_status_line("Instagram", &plan, false);
    assert!(ig_line.contains("Instagram DE") && !ig_line.contains("регион"));
}

#[test]
fn timeout_is_retried_as_transient_warmup_error() {
    assert!(is_transient_warmup_error(Some("TIMEOUT")));
    assert!(!is_transient_warmup_error(Some("IG_CHECKPOINT_REQUIRED")));
}

impl eframe::App for Park {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(handle) = &self.bg_warmup {
            handle
                .stop
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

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
        let allowed = !self.demo && self.snapshot.is_none() && self.pilot_end.is_none();
        if self.bg_warmup.is_some() {
            self.sync_background_warmup();
        } else {
            self.poll_warmup_auto_dispatch(ctx, allowed);
            self.poll_telegram_commands(ctx, allowed);
        }

        self.screens.poll(&self.rows, |s| {
            self.organizer
                .as_ref()
                .map(|org| org.alias(s))
                .unwrap_or_default()
        });
        if self.screens.queued_count() > 0 {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if self.passport {
            let mut close = false;
            let modal = chrome::modal("build-passport").show(ctx, |ui| {
                ui.set_width(340.);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Паспорт сборки").font(chrome::bold(ui, 17.5)));
                    chrome::trailing(ui, |ui| {
                        close = ui
                            .add_sized([26., 26.], egui::Button::new("×").frame(false))
                            .on_hover_text("Закрыть · Esc")
                            .clicked();
                    });
                });
                ui.add_space(6.);
                chrome::surface()
                    .fill(chrome::colors().canvas)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(concat!("DroidHub Desktop ", env!("CARGO_PKG_VERSION")))
                                .font(chrome::bold(ui, 14.5)),
                        );
                        ui.add_space(4.);
                        ui.weak(format!(
                            "{} · {} · {}",
                            std::env::consts::OS,
                            std::env::consts::ARCH,
                            if cfg!(debug_assertions) {
                                "отладочная сборка"
                            } else {
                                "оптимизированная сборка"
                            }
                        ));
                        ui.collapsing("Технические сведения", |ui| {
                            ui.label("Rust · egui · SQLite");
                            ui.label("Локальный ADB · 127.0.0.1:5037");
                        });
                    });
            });
            if close || modal.should_close() {
                self.passport = false;
            }
        }
        let pages = chrome::PAGES;
        self.settings.preferences.apply(ctx);
        self.history.report_window(ctx);
        if self
            .history
            .process_snapshot_retry(&mut self.actions, &json!(self.selected), allowed)
        {
            self.workspace
                .reset(&self.rows, &self.actions.retry_target());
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
        let footer_resp = egui::TopBottomPanel::bottom("footer")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(crate::chrome::colors().sidebar)
                    .inner_margin(egui::Margin::symmetric(14, 5)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if let Some(end) = self.pilot_end {
                        ui.label(format!(
                            "Проверка · осталось {} с",
                            end.saturating_duration_since(Instant::now()).as_secs()
                        ));
                    }
                    let summary = self.footer_summary();
                    let width = (ui.available_width() - 115.).clamp(60., 250.);
                    ui.allocate_ui_with_layout(
                        egui::vec2(width, 22.),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            if ui
                                .add(
                                    egui::Button::new(RichText::new(&summary).size(12.5).weak())
                                        .frame(false),
                                )
                                .on_hover_text("Состояние телефонов")
                                .clicked()
                            {
                                self.page = if self.error.is_some() { 6 } else { 7 };
                            }
                        },
                    );
                    if allowed && self.schedule.badge(ui) {
                        self.desk.overview();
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
                                    RichText::new(env!("CARGO_PKG_VERSION"))
                                        .font(egui::FontId::monospace(11.5))
                                        .color(crate::chrome::colors().muted),
                                )
                                .frame(false),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("Паспорт сборки")
                            .clicked()
                        {
                            self.passport = true;
                        }
                    });
                });
            });
        let fr = footer_resp.response.rect;
        ctx.layer_painter(footer_resp.response.layer_id).hline(
            fr.x_range(),
            fr.top() + 0.5,
            egui::Stroke::new(1_f32, crate::chrome::colors().line),
        );
        if let Some(editor) = &mut self.vault {
            editor.guard_navigation(ctx, &mut self.page);
        }
        self.settings.preferences.remember(self.page, allowed);
        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.style())
                    .inner_margin(egui::Margin::symmetric(18, 14)),
            )
            .show(ctx, |ui| self.content(ui, pages[self.page], allowed));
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
            self.history.leave_monitor();
            self.displayed_scripts_tab = None;
            self.phone_launch_pending = false;
            self.warmup_plans.leave();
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
        if self.page == 1 && !self.actions.message.is_empty() {
            ui.label(&self.actions.message);
        }
        if self.page != 2 {
            self.profiles.close_editor();
        }
        if self.page != 2 || !allowed {
            self.binding_editor = Default::default();
            self.connectivity.leave_page(allowed);
            self.network.leave_page();
        }
        if self.page != 3 {
            self.vault = None;
        }
        if self.page == 0 || self.page == 4 {
            self.opening.notice(ui);
        }
        if self.page != 4 || !allowed {
            self.advanced_screens = false;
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
        if !allowed || (self.page != 0 && !(self.page == 1 && self.scripts_tab == 0)) {
            self.thumbnails = Default::default();
        }
        if self.page != 0 {
            if matches!(self.page, 3 | 5..=8 | 11..=12) {
                let report = self.page == 6 && self.setup.in_report();
                let mut back = false;
                chrome::toolbar(ui, |ui| {
                    back = ui.button("← Назад").clicked();
                    if self.page != 3 {
                        ui.label(
                            RichText::new(if report {
                                "Отчёт для поддержки"
                            } else {
                                title
                            })
                            .font(chrome::bold(ui, 19.)),
                        );
                    }
                });
                if back {
                    self.go_back();
                    return;
                }
                ui.add_space(8.);
            }
            match self.page {
                9..=12 => {
                    let mut dialogs = std::mem::take(&mut self.settings);
                    dialogs.page(ui, self, allowed);
                    self.settings = dialogs;
                }
                8 => {
                    if !allowed {
                        ui.label("Привязки доступны в обычном режиме.");
                    } else if self.hub.show_links(ui, &self.rows) {
                        self.page = 5;
                    }
                }
                7 => {
                    let mut table = std::mem::take(&mut self.usb_table);
                    table.show(ui, self, allowed);
                    self.usb_table = table;
                }
                6 => self.diagnostics(ui, allowed),
                5 => {
                    if allowed {
                        self.hub.show(ui, &self.selected)
                    } else {
                        ui.label("Сервер доступен в обычном режиме.");
                    }
                }
                1 => {
                    self.scripts_header(ui);
                    if self.scripts_tab != 0 {
                        if self.scripts_tab != 3 || self.actions.report.is_none() {
                            self.desk.overview();
                        }
                        self.history.leave_monitor();
                        self.warmup_plans.leave();
                    }
                    if self.scripts_tab != 1 {
                        self.phone_launch_pending = false;
                    }
                    ui.add_space(8.);
                    let entering = self.displayed_scripts_tab.replace(self.scripts_tab)
                        != Some(self.scripts_tab);
                    if entering && self.phone_launch_pending {
                        self.catalog_search.clear();
                        self.scripts_catalog_filter = catalog::ModeFilter::All;
                    }
                    if entering && allowed {
                        self.history.enter_tab(self.scripts_tab);
                    }
                    if self.scripts_tab == 0 {
                        self.scripts_control_center(ui, allowed);
                        return;
                    }
                    egui::ScrollArea::vertical()
                        .id_salt(("scripts", self.scripts_tab))
                        .show(ui, |ui| match self.scripts_tab {
                            4 if self.demo => {
                                if let Some(id) = self.samples.show(ui) {
                                    self.history.choose_archive(id, &self.actions.run);
                                    self.scripts_tab = 2;
                                }
                            }
                            1 => self.scripts_catalog(ui, entering, false),
                            3 if self.actions.report.is_some() => {
                                let mut report = self.actions.report.take().unwrap();
                                let close = report.render_report(
                                    ui,
                                    &mut self.actions,
                                    &self.rows,
                                    |serial| {
                                        self.organizer
                                            .as_ref()
                                            .map(|org| org.alias(serial))
                                            .unwrap_or_default()
                                    },
                                    allowed,
                                );
                                self.history.transfer_report_requests(&mut report);
                                if close {
                                    self.actions.message.clear();
                                    self.scripts_tab = report.return_tab;
                                } else {
                                    self.actions.report = Some(report);
                                }
                            }
                            3 => {
                                chrome::toolbar(ui, |ui| {
                                    ui.label(
                                        RichText::new(
                                            self.actions.workspace_title().unwrap_or("Сценарий"),
                                        )
                                        .font(chrome::bold(ui, 19.)),
                                    );
                                    if let Some(kind) = self.actions.workspace_kind() {
                                        let (fg, bg, border) = kind.pill_colors();
                                        chrome::pill(ui, kind.badge(), fg, bg, border);
                                    }
                                });
                                if !self.actions.description().is_empty() {
                                    ui.weak(self.actions.description());
                                }
                                ui.add_space(8.);
                                chrome::surface().show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().interact_size.y = 28.;
                                    ui.spacing_mut().item_spacing.y = 8.;
                                    let alias = |serial: &str| {
                                        self.organizer
                                            .as_ref()
                                            .map(|org| org.alias(serial))
                                            .unwrap_or_default()
                                    };
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Телефоны").font(chrome::bold(ui, 14.5)),
                                        );
                                        chrome::pill(
                                            ui,
                                            &format!("{}", self.workspace.targets.len()),
                                            chrome::colors().text,
                                            chrome::colors().control,
                                            chrome::colors().line,
                                        );
                                        chrome::trailing(ui, |ui| {
                                            if ui
                                                .add_enabled(
                                                    !self.actions.busy(),
                                                    egui::Button::new("Выбрать телефоны…"),
                                                )
                                                .clicked()
                                            {
                                                self.picker = Some(
                                                    picker::Picker::new(
                                                        &self.rows,
                                                        &self.workspace.targets,
                                                        alias,
                                                    )
                                                    .single_phone(self.actions.single_phone()),
                                                );
                                            }
                                        });
                                    });
                                    let inventory = self.hub.inventory(&self.rows);
                                    self.workspace.table(ui, &self.rows, alias, |serial, tid| {
                                        self.marks.charge(serial, tid, inventory.charge(serial))
                                    });
                                });
                                ui.add_space(8.);
                                chrome::surface().show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().interact_size.y = 28.;
                                    ui.spacing_mut().item_spacing.y = 8.;
                                    ui.label(
                                        RichText::new("Настройка запуска")
                                            .font(chrome::bold(ui, 14.5)),
                                    );
                                    self.actions.set_phone_names(self.workspace.names(
                                        &self.rows,
                                        |serial| {
                                            self.organizer
                                                .as_ref()
                                                .map(|org| org.alias(serial))
                                                .unwrap_or_default()
                                        },
                                    ));
                                    self.actions.scripts(
                                        ui,
                                        &json!(self.workspace.targets),
                                        &self.workspace.excluded,
                                        allowed
                                            && picker::current(&self.rows, &self.workspace.targets),
                                        self.demo.then_some(&mut self.history),
                                        picker::current(&self.rows, &self.workspace.targets),
                                    );
                                });
                            }
                            _ => {
                                if self.demo {
                                    if self.samples.links(ui, false) {
                                        self.scripts_tab = 4;
                                        return;
                                    }
                                    if !self.history.demo_archive(ui) {
                                        if let Some(view) = self.history.preview_history(ui) {
                                            let mut view = view;
                                            view.return_tab = 2;
                                            self.actions.open_report(view);
                                            self.scripts_tab = 3;
                                            ui.ctx().request_repaint();
                                        }
                                    }
                                    return;
                                }
                                let org = self.organizer.as_ref();
                                if self.history.show(
                                    ui,
                                    &mut self.actions,
                                    &bindings,
                                    &self.rows,
                                    |serial| org.map(|o| o.alias(serial)).unwrap_or_default(),
                                    allowed,
                                ) {
                                    if self.actions.report.is_none() {
                                        self.workspace
                                            .reset(&self.rows, &self.actions.retry_target());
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
                2 => self.network_page(ui, allowed),
                3 => {
                    let editor = self.vault.get_or_insert_with(Default::default);
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        if allowed {
                            editor.show(
                                ui,
                                vault_ui::Store::Disk(&history::storage_dir().join("vault.dhv")),
                            );
                        } else if self.demo && self.snapshot.is_none() && self.pilot_end.is_none() {
                            editor.show(ui, vault_ui::Store::Demo(&self.demo_vault));
                        } else {
                            editor.preview(ui);
                        }
                    });
                    if let Some(account) = editor.take_open_plan() {
                        self.desk.open_plan(account.clone());
                        self.warmup_plans.select_account(account);
                        self.scripts_tab = 0;
                        self.page = 1;
                    }
                }
                _ => {
                    if !allowed
                        || ((!self.advanced_screens || self.selected.is_empty())
                            && !self.screens.has_windows()
                            && !self.opening.has_slots())
                    {
                        self.opening.leave();
                        self.wall = Default::default();
                        self.viewer = None;
                        self.choose_screens(ui, allowed);
                        return;
                    }
                    if !self.opening.has_slots() {
                        ui.horizontal_wrapped(|ui| {
                            ui.heading(title);
                            if self.advanced_screens
                                && !self.screens.has_windows()
                                && ui.button("К выбору телефона").clicked()
                            {
                                self.advanced_screens = false;
                            }
                        });
                    }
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
        if !self.table_view && self.card.is_some() {
            egui::SidePanel::right("park-details")
                .exact_width(296.)
                .resizable(false)
                .show_separator_line(false)
                .frame(egui::Frame::new().inner_margin(egui::Margin {
                    left: 12,
                    ..Default::default()
                }))
                .show_inside(ui, |ui| {
                    egui::Frame::new()
                        .fill(chrome::colors().surface)
                        .corner_radius(10)
                        .stroke(egui::Stroke::new(1_f32, chrome::colors().line))
                        .inner_margin(14)
                        .show(ui, |ui| {
                            ui.set_min_size(ui.available_size());
                            if let Some(mut card) = self.card.take() {
                                if card.docked(ui, self, allowed) {
                                    self.card = Some(card);
                                }
                            }
                        });
                });
        }
        if self.page != 0 {
            return;
        }
        ui.spacing_mut().button_padding = egui::vec2(10., 5.);
        ui.spacing_mut().item_spacing.x = 6.;
        let ready = self.rows.iter().filter(|v| v["status"] == "ready").count();
        let org = self.organizer.as_mut().unwrap();
        self.marks.include_group(org.active_members());
        let missing = self.marks.missing(&self.rows);
        let inventory = self.hub.inventory(self.rows.iter().chain(&missing));
        let (extra, attention) = inventory.extra_counts();
        let mut refresh = false;
        let find = self.wizard.is_none()
            && ui.input_mut(|i| {
                i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)
                    || i.consume_key(egui::Modifiers::CTRL, egui::Key::F)
            });
        self.park_controls |= find;
        let filtered = self.filter != ParkFilter::All || !self.search.is_empty() || org.filtered();
        let total = self.rows.len() + missing.len() + extra;
        let mut focus_list = false;
        let show_filters = self.park_controls || filtered || total > 4 || org.managing();
        chrome::toolbar(ui, |ui| {
            ui.label(RichText::new("Телефоны").font(chrome::bold(ui, 19.)));
            if total > 0 && ui.available_width() > 385. {
                ui.weak(format!("Готовы {ready} из {total}"));
            }
            chrome::trailing(ui, |ui| {
                let mut view = self.table_view;
                if chrome::segmented(
                    ui,
                    &mut view,
                    &[
                        (false, "Сетка", Some("Карточки телефонов")),
                        (true, "Таблица", Some("Список и групповые действия")),
                    ],
                ) {
                    self.table_view = view;
                    self.card = None;
                    ctx.request_discard("park view changed");
                }
                let filter_label = if show_filters {
                    "Фильтры ▴"
                } else if filtered {
                    "Фильтры · активны ▾"
                } else {
                    "Фильтры ▾"
                };
                let filter_btn = egui::Button::new(RichText::new(filter_label).size(13.).color(
                    if show_filters || filtered {
                        chrome::colors().text
                    } else {
                        chrome::colors().muted
                    },
                ))
                .fill(if show_filters {
                    chrome::colors().control
                } else {
                    chrome::colors().surface
                })
                .stroke(egui::Stroke::new(1_f32, chrome::colors().line))
                .corner_radius(7)
                .min_size(egui::vec2(0., 30.));
                if ui
                    .add(filter_btn)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("Фильтры, поиск, группы и помощь с USB")
                    .clicked()
                {
                    self.park_controls = !self.park_controls;
                }
            });
        });
        if show_filters {
            ui.add_space(6.);
            let attention_count = self.rows.len() + missing.len() - ready + attention;
            let all_label = format!("Все {total}");
            let ready_label = format!("Готовы {ready}");
            let attn_label = format!("Помощь {attention_count}");
            chrome::surface()
                .corner_radius(9)
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(8., 6.);
                        chrome::segmented(
                            ui,
                            &mut self.filter,
                            &[
                                (ParkFilter::All, all_label.as_str(), None),
                                (ParkFilter::Ready, ready_label.as_str(), None),
                                (ParkFilter::Attention, attn_label.as_str(), None),
                            ],
                        );
                        let mut field = egui::TextEdit::singleline(&mut self.search)
                            .hint_text("Поиск по имени или модели")
                            .margin(egui::Margin::symmetric(8, 5))
                            .desired_width((ui.available_width() - 360.).clamp(130., 220.))
                            .show(ui);
                        field
                            .response
                            .clone()
                            .on_hover_text(if cfg!(target_os = "macos") {
                                "Поиск по имени, модели, серийному номеру или статусу · ⌘F"
                            } else {
                                "Поиск по имени, модели, серийному номеру или статусу · Ctrl+F"
                            });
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
                        if !self.search.is_empty()
                            && ui
                                .small_button("×")
                                .on_hover_text("Очистить поиск · Esc")
                                .clicked()
                        {
                            self.search.clear();
                            field.response.request_focus();
                        }
                        org.toolbar(ui, &self.marks.all(&self.selected), &self.marks);
                        if ui.button("Помощь с USB").clicked() {
                            self.wizard = Some(setup::Wizard::default());
                        }
                        refresh = ui
                            .add_enabled(self.pending.is_none(), egui::Button::new("Обновить"))
                            .clicked();
                        if filtered && ui.button("Сбросить").clicked() {
                            self.filter = ParkFilter::All;
                            self.search.clear();
                            org.clear_filter();
                        }
                    });
                });
        }
        ui.add_space(10.);
        if let Some(error) = &self.error {
            self.thumbnails = Default::default();
            ui.colored_label(
                chrome::colors().error,
                if self.snapshot.is_some() {
                    "Нет актуальных данных монитора"
                } else {
                    "Не удалось получить список телефонов через ADB"
                },
            );
            ui.horizontal_wrapped(|ui| {
                if ui.button("Открыть диагностику").clicked() {
                    self.page = 6;
                }
                refresh |= ui
                    .add_enabled(self.pending.is_none(), egui::Button::new("Повторить"))
                    .clicked();
            });
            ui.collapsing("Подробности ошибки", |ui| {
                ui.label(error);
            });
            if refresh {
                self.refresh(&ctx);
            }
            return;
        }
        if self.updated.is_none() && missing.is_empty() && !inventory.has_extra() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Ищем телефоны…");
            });
            if refresh {
                self.refresh(&ctx);
            }
            return;
        }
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
        let phone_names = org.phone_names(self.rows.iter().chain(&missing));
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
        let current_index = previous
            .and_then(|id| keys.iter().position(|k| *k == id))
            .or_else(|| (!keys.is_empty()).then_some(0));
        self.current_row = current_index.map(|i| keys[i]);
        if previous != self.current_row {
            self.card = None;
            ctx.request_repaint();
        }
        let fresh = allowed
            && self.error.is_none()
            && self
                .updated
                .is_some_and(|at| at.elapsed() < Duration::from_secs(5));
        let current_target = current_index
            .filter(|_| fresh && previous == self.current_row)
            .and_then(|i| visible_rows[i]["serial"].as_str())
            .and_then(|s| ready_rows.get_key_value(s));
        if self.table_view {
            chrome::registry_summary(ui, &self.rows);
        }
        let has_marks = !self.marks.all(&self.selected).is_empty();
        if self.table_view || has_marks {
            let stop_enabled = allowed && self.screens.has_selected(&self.selected, &ready_rows);
            let stacked = has_marks
                && ui.available_width()
                    < if self.table_view {
                        if stop_enabled || self.marks.has_hidden_or_unavailable() {
                            980.
                        } else {
                            860.
                        }
                    } else {
                        740.
                    };
            egui::TopBottomPanel::bottom("selection")
                .default_height(if stacked { 76. } else { 44. })
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .fill(crate::chrome::colors().surface)
                        .stroke(egui::Stroke::new(1_f32, crate::chrome::colors().line))
                        .corner_radius(9)
                        .inner_margin(egui::Margin::symmetric(12, 8)),
                )
                .show_inside(ui, |ui| {
                    ui.spacing_mut().interact_size.y = 28.;
                    ui.spacing_mut().item_spacing.x = 6.;
                    ui.spacing_mut().button_padding = egui::vec2(8., 4.);
                    ui.horizontal_wrapped(|ui| {
                        let summary = self.marks.summary(&self.selected);
                        let n = self.marks.all(&self.selected).len();
                        let label_text =
                            if self.table_view && self.marks.has_hidden_or_unavailable() {
                                summary.clone()
                            } else {
                                self.marks.compact_summary(&self.selected)
                            };
                        ui.colored_label(
                            if n == 0 {
                                crate::chrome::colors().muted
                            } else {
                                crate::chrome::colors().text
                            },
                            RichText::new(label_text).font(chrome::bold(ui, 13.)),
                        )
                        .on_hover_text(summary);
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
                        if has_marks
                            && ui
                                .add(egui::Button::new("Снять выбор").frame(false))
                                .clicked()
                        {
                            self.selected.clear();
                            self.marks.clear();
                        }
                        // A press and release must belong to the same USB row.
                        let single = self.table_view
                            && ui
                                .push_id(("open-current", self.current_row), |ui| {
                                    ui.add_enabled(
                                        current_target.is_some(),
                                        egui::Button::new(
                                            current_index
                                                .and_then(|i| visible_rows[i]["serial"].as_str())
                                                .and_then(|s| phone_names.get(s))
                                                .map(|name| format!("Экран · {name}"))
                                                .unwrap_or_else(|| "Экран телефона".to_owned()),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text("Открыть экран этого телефона, сохранив отметки")
                                    .clicked()
                                })
                                .inner;
                        if single {
                            if let Some((serial, tid)) = current_target {
                                self.opening.embed(vec![(serial.clone(), tid.clone())]);
                                self.page = 4;
                            }
                        }
                        if !has_marks {
                            return;
                        }
                        if stacked {
                            ui.end_row();
                        }
                        let enabled = fresh && !self.selected.is_empty();
                        let open_count = self.selected.len();
                        let open_enabled = enabled;
                        let layout =
                            egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true);
                        ui.with_layout(layout, |ui| {
                            if ui
                                .add_enabled(
                                    open_enabled,
                                    crate::chrome::primary_if(
                                        open_enabled,
                                        screen_open::open_label(open_count),
                                    ),
                                )
                                .clicked()
                            {
                                if self.opening.request(
                                    &visible_rows,
                                    &self.selected,
                                    &self.marks,
                                    |s| phone_names.get(s).cloned().unwrap_or_else(|| org.alias(s)),
                                ) {
                                    self.page = 4;
                                }
                            }
                            if ui
                                .add_enabled(enabled, egui::Button::new("Выбрать скрипт…"))
                                .clicked()
                            {
                                self.actions.invalidate_plan();
                                self.marks
                                    .launch(&mut self.workspace, &self.rows, &self.selected);
                                self.phone_launch_pending = true;
                                self.scripts_tab = 1;
                                self.page = 1;
                            }
                            if ui
                                .add_enabled(enabled, egui::Button::new("Сеть…"))
                                .clicked()
                            {
                                self.page = 2;
                                self.network.cascades_tab = false;
                                self.network_selected.clone_from(&self.selected);
                                self.connectivity.reveal_proxy(&self.network_selected);
                            }
                            if stop_enabled && ui.add(chrome::destructive("Закрыть окна")).clicked()
                            {
                                self.screens.stop_selected(&self.selected, &ready_rows);
                            }
                        });
                    });
                });
        }

        let table = self.table_view;
        let columns = if table {
            1
        } else {
            park_columns(ui.available_width()).min(visible_rows.len().max(1))
        };
        let preview_aspect = (!table)
            .then(|| {
                visible_rows
                    .iter()
                    .filter_map(|row| {
                        let serial = row["serial"].as_str()?;
                        let tid = row["transport"].as_str()?;
                        self.thumbnails.aspect(serial, tid)
                    })
                    .reduce(f32::max)
            })
            .flatten();
        let (width, preview_height) = if table {
            let w = ui.available_width().max(461.);
            (
                w,
                ((w - 18.) * 2.).min((ui.available_height() - 124.).max(176.)),
            )
        } else {
            park_card_size(
                ui.available_width(),
                ui.available_height(),
                columns,
                preview_aspect,
            )
        };
        let preview_width = width - 18.;
        let page_rows = ((ui.available_height() - park_table::HEIGHT) / (park_table::HEIGHT + 2.))
            .floor()
            .max(1.) as usize;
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
                    egui::Grid::new(("park-tiles", table, columns))
                        .num_columns(columns)
                        .spacing([8., if table { 2. } else { 8. }])
                        .min_col_width(width)
                        .max_col_width(width)
                        .show(ui, |ui| {
                            for (i, row) in visible_rows.into_iter().enumerate() {
                                let field = |key: &str| row[key].as_str().unwrap_or("—");
                                let serial = field("serial");
                                let tid = field("transport");
                                let local = droidhub_core::pilot_usb::local(serial);
                                let ready =
                                    allowed && ready_rows.get(serial).is_some_and(|t| t == tid);
                                let name = phone_names
                                    .get(serial)
                                    .map(String::as_str)
                                    .unwrap_or(serial);
                                count += 1;
                                let (status, color) = label(row);
                                let mut checked = self.selected.contains_key(serial)
                                    || self.marks.checked(serial);
                                if table {
                                    let state = match status {
                                        "Готов" => if inventory.charge(serial).is_some() {
                                            "Готов · USB + Hub"
                                        } else {
                                            "Готов · USB"
                                        }
                                        .to_owned(),
                                        "Нет связи" => "Нет связи".to_owned(),
                                        _ => status.to_owned(),
                                    };
                                    let (response, check) = park_table::Row {
                                        name,
                                        serial,
                                        status: &state,
                                        color,
                                        checked,
                                        current: self.current_row == Some(keys[i]),
                                        charge: &self.marks.charge(
                                            serial,
                                            tid,
                                            inventory.charge(serial),
                                        ),
                                        seen: self.marks.seen_at(serial),
                                    }
                                    .show(ui, width, keys[i]);
                                    if local
                                        && (toggle == Some(i)
                                            || (check
                                                && response.clicked()
                                                && !response.double_clicked()))
                                    {
                                        self.marks.mark(
                                            &mut self.selected,
                                            serial,
                                            ready_rows.get(serial),
                                            !checked,
                                        );
                                    }
                                    if response.clicked() || focus == Some(i) {
                                        response.request_focus();
                                        self.current_row = Some(keys[i]);
                                        self.card = None;
                                    }
                                    if keyboard_target == Some(i) {
                                        ui.scroll_to_rect(response.rect, None);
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
                                    if fresh
                                        && ready
                                        && (open == Some(i)
                                            || (!check && response.double_clicked()))
                                    {
                                        self.card = None;
                                        self.opening
                                            .embed(vec![(serial.to_owned(), tid.to_owned())]);
                                        self.page = 4;
                                    }
                                    ui.end_row();
                                    continue;
                                }
                                let is_inspected =
                                    self.card.is_some() && self.current_row == Some(keys[i]);
                                let card_out = egui::Frame::new()
                                    .inner_margin(9)
                                    .corner_radius(10)
                                    .fill(if checked {
                                        ui.visuals().selection.bg_fill
                                    } else if is_inspected {
                                        crate::chrome::colors().control
                                    } else {
                                        crate::chrome::colors().surface
                                    })
                                    .show(ui, |ui| {
                                        ui.set_width(preview_width);
                                        ui.scope_builder(
                                            egui::UiBuilder::new()
                                                .id_salt(keys[i])
                                                .layout(egui::Layout::top_down(egui::Align::Min)),
                                            |ui| {
                                                ui.spacing_mut().item_spacing.y = 4.;
                                                let hub = inventory.charge(serial);
                                                let battery =
                                                    self.marks.charge_value(serial, tid, hub);
                                                let tile = if ready {
                                                    self.thumbnails.tile(serial, tid)
                                                } else {
                                                    None
                                                };
                                                let mode = tile.as_ref().map(|t| t.status());
                                                let title = chrome::tile_title(
                                                    ui,
                                                    name,
                                                    serial,
                                                    field("status") == "ready",
                                                    battery,
                                                    || self.marks.charge(serial, tid, hub),
                                                );
                                                let (check_changed, header) = chrome::tile_status(
                                                    ui,
                                                    local,
                                                    &mut checked,
                                                    status,
                                                    color,
                                                    |ui| {
                                                        inventory.linked(ui, serial);
                                                    },
                                                );
                                                let header = header.on_hover_text(format!(
                                                    "{status} · {}",
                                                    self.marks.seen_at(serial)
                                                ));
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
                                                    ui.ctx().request_repaint();
                                                }
                                                let (rect, _) = ui.allocate_exact_size(
                                                    egui::vec2(preview_width, preview_height),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter().rect_filled(
                                                    rect,
                                                    9.,
                                                    crate::chrome::colors().inset,
                                                );
                                                ui.painter().rect_stroke(
                                                    rect,
                                                    9.,
                                                    egui::Stroke::new(
                                                        1_f32,
                                                        crate::chrome::colors()
                                                            .line
                                                            .gamma_multiply(0.8),
                                                    ),
                                                    egui::StrokeKind::Inside,
                                                );
                                                let inner_rect = rect.shrink(1.);
                                                let mut preview = ui.new_child(
                                                    egui::UiBuilder::new()
                                                        .max_rect(inner_rect)
                                                        .layout(
                                                            egui::Layout::top_down(
                                                                egui::Align::Center,
                                                            )
                                                            .with_main_align(egui::Align::Center),
                                                        ),
                                                );
                                                preview.set_clip_rect(
                                                    inner_rect.intersect(ui.clip_rect()),
                                                );
                                                if ready {
                                                    if self.card.is_some()
                                                        && self.current_row == Some(keys[i])
                                                    {
                                                        candidates.inspect(serial, tid);
                                                    } else {
                                                        candidates.add(
                                                            serial,
                                                            tid,
                                                            checked,
                                                            ui.is_rect_visible(
                                                                rect.expand2(egui::vec2(8., 38.)),
                                                            ),
                                                        );
                                                    }
                                                }
                                                if let Some(tile) = tile {
                                                    tile.show(&mut preview);
                                                }
                                                if preview.min_rect().height() < 1. {
                                                    chrome::preview_hint(
                                                        ui,
                                                        rect,
                                                        field("status"),
                                                        row["missing"] == true,
                                                    );
                                                }
                                                let response = ui
                                                    .interact(rect, keys[i], egui::Sense::click())
                                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                    .on_hover_text(match mode {
                                                        Some(mode) => format!(
                                                            "{mode} · Нажмите для подробностей"
                                                        ),
                                                        None => {
                                                            "Открыть карточку телефона".to_owned()
                                                        }
                                                    });
                                                if check_changed || toggle == Some(i) {
                                                    response.request_focus();
                                                }
                                                if response.clicked()
                                                    || title.clicked()
                                                    || header.clicked()
                                                    || focus == Some(i)
                                                {
                                                    response.request_focus();
                                                    self.current_row = Some(keys[i]);
                                                    if local {
                                                        self.card = Some(card::Card::new(row));
                                                    }
                                                    ui.ctx().request_repaint();
                                                }
                                                if keyboard_target == Some(i) {
                                                    ui.scroll_to_rect(
                                                        title.rect.union(header.rect),
                                                        None,
                                                    );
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
                                                let mut quick_screen = false;
                                                if ready {
                                                    ui.horizontal(|ui| {
                                                        ui.spacing_mut().button_padding =
                                                            egui::vec2(6., 5.);
                                                        let wide = preview_width >= 234.;
                                                        quick_screen = ui
                                                            .add_enabled(
                                                                fresh,
                                                                chrome::primary_if(
                                                                    fresh,
                                                                    if wide {
                                                                        "Открыть экран"
                                                                    } else {
                                                                        "Экран"
                                                                    },
                                                                ),
                                                            )
                                                            .clicked();
                                                        if ui
                                                            .add_enabled(
                                                                fresh,
                                                                egui::Button::new(if wide {
                                                                    "Выбрать скрипт"
                                                                } else {
                                                                    "Скрипты"
                                                                }),
                                                            )
                                                            .clicked()
                                                        {
                                                            self.actions.invalidate_plan();
                                                            self.workspace.reset(
                                                                &self.rows,
                                                                &BTreeMap::from([(
                                                                    serial.to_owned(),
                                                                    tid.to_owned(),
                                                                )]),
                                                            );
                                                            self.phone_launch_pending = true;
                                                            self.scripts_tab = 1;
                                                            self.page = 1;
                                                        }
                                                    });
                                                }
                                                let screen = quick_screen
                                                    || response.double_clicked()
                                                    || title.double_clicked()
                                                    || header.double_clicked()
                                                    || open == Some(i);
                                                if fresh && ready && screen {
                                                    self.card = None;
                                                    self.opening.embed(vec![(
                                                        serial.to_owned(),
                                                        tid.to_owned(),
                                                    )]);
                                                    self.page = 4;
                                                }
                                                (
                                                    response.has_focus()
                                                        || (self.card.is_some()
                                                            && self.current_row == Some(keys[i])),
                                                    response.hovered()
                                                        || title.hovered()
                                                        || header.hovered(),
                                                )
                                            },
                                        )
                                        .inner
                                    });
                                let _ = card_out.inner;
                                ui.painter().rect_stroke(
                                    card_out.response.rect,
                                    10.,
                                    egui::Stroke::new(1_f32, crate::chrome::colors().line),
                                    egui::StrokeKind::Inside,
                                );
                                if (i + 1) % columns == 0 {
                                    ui.end_row();
                                }
                            }
                        });
                    if self.filter != ParkFilter::Ready {
                        count += inventory.show_extra(
                            ui,
                            org,
                            &query,
                            self.filter == ParkFilter::Attention,
                        );
                    }
                    if count == 0 {
                        let empty =
                            self.rows.is_empty() && missing.is_empty() && !inventory.has_extra();
                        chrome::empty_grid(ui, empty, grid_height);
                    }
                });
        };
        if table {
            egui::ScrollArea::horizontal()
                .id_salt("park-table-x")
                .show(ui, |ui| {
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

    fn dispatch_plan_action(&mut self, ui: &mut egui::Ui, action: warmup_plans_ui::PlanAction) {
        match action {
            warmup_plans_ui::PlanAction::StopRun(run_id) => {
                self.actions
                    .submit(ui, json!({"op":"cancel","run_id":run_id}));
            }
            warmup_plans_ui::PlanAction::OpenRun(run_id) => {
                self.actions
                    .open_report(history::History::following(&run_id));
                self.scripts_tab = 3;
            }
            ref action @ warmup_plans_ui::PlanAction::CheckRegion { ref device_id, .. } => {
                let tid = park_selection::transport(&self.rows, device_id);
                match tid {
                    Some(transport) => {
                        self.actions
                            .trigger_google_region_check(ui.ctx(), action, transport);
                        self.warmup_plans.set_error("");
                    }
                    None => {
                        self.warmup_plans
                            .set_error("Телефон не подключён или не готов к проверке по USB.");
                    }
                }
            }
            ref action @ warmup_plans_ui::PlanAction::RunDay { ref device_id, .. } => {
                let tid = park_selection::transport(&self.rows, device_id);
                match tid {
                    Some(transport) => {
                        self.actions
                            .trigger_google_warmup_day(ui.ctx(), action, transport, false);
                        self.warmup_plans.set_error("");
                    }
                    None => {
                        self.warmup_plans
                            .set_error("Телефон не подключён или не готов к запуску по USB.");
                    }
                }
            }
        }
    }
}

#[path = "droidhub/benchmark.rs"]
mod benchmark;
fn park_columns(width: f32) -> usize {
    ((width / 172.).floor() as usize).max(1)
}

fn park_card_size(avail_w: f32, avail_h: f32, columns: usize, aspect: Option<f32>) -> (f32, f32) {
    let cols = columns.max(1) as f32;
    let max_col = if columns >= 3 { 234. } else { 430. };
    let slot_w = (avail_w / cols - 8.).clamp(164., max_col);
    let max_preview_w = (slot_w - 18.).max(146.);
    let max_preview_h = (avail_h - 124.).max(176.);
    let ratio = aspect.unwrap_or(0.47).clamp(0.42, 2.3);
    let fit_w = max_preview_w.min(max_preview_h * ratio);
    let fit_h = (fit_w / ratio).min(max_preview_h);
    let preview_w = fit_w.clamp(146., max_preview_w).floor();
    let preview_h = fit_h.clamp(176., max_preview_h).floor();
    let card_w = (preview_w + 18.).clamp(164., slot_w.floor());
    (card_w, preview_h)
}

#[test]
fn park_grid_matches_tk_slot_width() {
    for (width, count) in [(0., 1), (343., 1), (344., 2), (527., 3), (688., 4)] {
        assert_eq!(park_columns(width), count);
    }
}

#[test]
fn park_card_size_fits_phone_aspect_across_window_sizes() {
    // 9:20 portrait phone (720x1600, aspect = 0.45) in standard window: no wide black bars.
    let (w, h) = park_card_size(1000., 620., 1, Some(0.45));
    let preview_w = w - 18.;
    assert_eq!(h, 496.);
    assert!(
        (preview_w - h * 0.45).abs() <= 2.,
        "preview_w={preview_w}, h={h}"
    );

    // Tall window grows cleanly up to max_col without excess bars.
    let (w, h) = park_card_size(1200., 900., 1, Some(0.45));
    let preview_w = w - 18.;
    assert!(w <= 430. && h <= 776.);
    assert!(
        (preview_w - h * 0.45).abs() <= 2.,
        "preview_w={preview_w}, h={h}"
    );

    // Narrow window respects available width and shrinks height proportionally.
    let (w, h) = park_card_size(300., 800., 1, Some(0.45));
    assert!(w <= 292. && w >= 164.);
    assert!(((w - 18.) / h - 0.45).abs() < 0.02);

    // Small/short window keeps minimum usable card width and height.
    let (w, h) = park_card_size(700., 300., 1, Some(0.45));
    assert!(w >= 164. && h >= 176.);

    // Landscape phone avoids tall vertical black bars.
    let (w, h) = park_card_size(1000., 620., 1, Some(2.0));
    assert_eq!(w, 430.);
    assert!((h - (w - 18.) / 2.0).abs() <= 2., "w={w}, h={h}");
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
    if cli.len() == 1 && cli[0] == "--check-bundled-tools" {
        if let Err(message) = tools::check_bundled() {
            eprintln!("{message}");
            std::process::exit(1);
        }
        println!(r#"{{"ok":true,"bundled_tools":4}}"#);
        return Ok(());
    }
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
        if !cfg!(feature = "mac-lab") {
            park.startup_adb = park.tools.bundled_adb();
        }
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
            }
            Ok(None) => {}
            Err(e) => park.actions.message = format!("Ошибка восстановления журнала: {e}"),
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(app_icon())
            .with_inner_size([1220., 720.])
            .with_min_inner_size([940., 540.]),
        ..Default::default()
    };
    eframe::run_native(
        "DroidHub",
        options,
        Box::new(move |cc| {
            chrome::initial_theme(&cc.egui_ctx);
            if !park.demo && park.snapshot.is_none() && park.pilot_end.is_none() {
                park.settings.preferences = settings::Preferences::load();
                park.page = park.settings.preferences.initial_page();
                park.bg_warmup = Some(spawn_background_warmup_daemon(cc.egui_ctx.clone()));
            }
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
        assert!(
            park.selected.is_empty(),
            "old focus cannot select a replacement row"
        );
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

#[test]
fn usb_hub_disconnect_and_mass_reconnect_never_retargets_old_selection() {
    let mut park = Park::default();
    let ctx = egui::Context::default();
    park.rows = (1..=5)
        .map(|i| {
            json!({
                "serial": format!("P{i}"),
                "usb": format!("1-{i}"),
                "transport": i.to_string(),
                "status": "ready"
            })
        })
        .collect();
    for i in 1..=3 {
        park.selected.insert(format!("P{i}"), i.to_string());
    }
    park.workspace.reset(&park.rows, &park.selected);
    assert_eq!(park.workspace.targets.len(), 3);

    // 1. Simultaneous USB hub disconnect: all 5 phones vanish in one poll.
    let (tx, rx) = mpsc::channel();
    tx.send(Ok(Vec::new())).unwrap();
    park.pending = Some(rx);
    park.poll(&ctx);
    assert!(park.rows.is_empty());
    assert!(park.selected.is_empty());
    assert!(park.workspace.targets.is_empty());
    assert_eq!(park.workspace.excluded.len(), 3);

    // 2. Hub reconnects with shifted transport IDs and swapped USB ports.
    let reconnected: Vec<Value> = (1..=5)
        .map(|i| {
            json!({
                "serial": format!("P{i}"),
                "usb": format!("1-{}", 6 - i),
                "transport": (i + 10).to_string(),
                "status": "ready"
            })
        })
        .collect();
    let (tx, rx) = mpsc::channel();
    tx.send(Ok(reconnected)).unwrap();
    park.pending = Some(rx);
    park.poll(&ctx);
    assert_eq!(park.rows.len(), 5);
    assert!(park.selected.is_empty());
    assert!(park.workspace.targets.is_empty());
    assert_eq!(park.workspace.excluded.len(), 3);

    // 3. Duplicate serial appears on two USB ports: marked conflict, never selectable.
    let duplicated = vec![
        json!({"serial":"DUP1","usb":"1-1","transport":"21","status":"conflict"}),
        json!({"serial":"DUP1","usb":"1-2","transport":"22","status":"conflict"}),
    ];
    let (tx, rx) = mpsc::channel();
    tx.send(Ok(duplicated)).unwrap();
    park.pending = Some(rx);
    park.poll(&ctx);
    assert!(park.selected.is_empty());
    assert!(park.workspace.targets.is_empty());
}
