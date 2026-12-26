//! Сетевой модуль Desktop: только чтение `network-module.sqlite3`.
//!
//! Представление намеренно не читает секреты: `vless_uri`, `rotation_url`,
//! `vless_template`, `notes`, `endpoint`, `http_proxy` и прочие поля с
//! учётными данными в запросы не попадают.

use eframe::egui::{self, RichText};
use rusqlite::{Connection, OpenFlags};
use std::{
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Weak},
    time::{Duration, Instant},
};

const BUSY_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Debug, Default)]
struct Snapshot {
    cascades: Vec<Cascade>,
    bindings: Vec<Binding>,
    exits: Vec<ExitState>,
}

#[derive(Debug)]
struct Cascade {
    id: String,
    name: String,
    protocol: String,
    entry_host: String,
    entry_port: i64,
    exit_host: String,
    exit_port: i64,
    expected_country: String,
    is_active: bool,
    updated_at: String,
}

#[derive(Debug)]
struct Binding {
    serial: String,
    slot_name: String,
    mode: String,
    cascade_id: String,
    expected_country: String,
    updated_at: String,
}

#[derive(Debug)]
struct ExitState {
    serial: String,
    exit_ip: String,
    country_code: String,
    country_name: String,
    city: String,
    checked_at: String,
}

const TCP_LIMIT: Duration = Duration::from_secs(3);
pub(super) type Timing = Result<u128, &'static str>;
const TIMEOUT: &str = "Время ожидания истекло";

pub(super) fn measure_node(host: &str, port: i64) -> Timing {
    let guard = Arc::new(());
    measure(host, port, Instant::now(), Arc::downgrade(&guard))
}

#[derive(Debug, Default, Clone)]
pub(super) struct PhoneOverview {
    pub slot: String,
    pub mode: String,
    pub cascade_name: String,
    pub expected_country: String,
    pub cached_ip: String,
    pub cached_cc: String,
    pub cached_stale: Option<&'static str>,
}

fn measure(host: &str, port: i64, started: Instant, active: Weak<()>) -> Timing {
    use std::net::{TcpStream, ToSocketAddrs};
    let host = super::profiles::clean_host(host).map_err(|_| "Некорректный адрес")?;
    let port = u16::try_from(port)
        .ok()
        .filter(|p| *p > 0)
        .ok_or("Некорректный порт")?;
    if host.is_empty() {
        return Err("Адрес не задан");
    }
    let bracketed = host.starts_with('[') || host.ends_with(']');
    let host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&host);
    if (bracketed || host.contains(':')) && host.parse::<std::net::Ipv6Addr>().is_err() {
        return Err("Некорректный адрес");
    }
    let addresses = (host, port)
        .to_socket_addrs()
        .map_err(|_| "Не удалось определить адрес")?;
    let mut reason = "Нет доступных адресов";
    for addr in addresses {
        if active.upgrade().is_none() {
            return Err("Проверка отменена");
        }
        let remaining = TCP_LIMIT.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(TIMEOUT);
        }
        match TcpStream::connect_timeout(&addr, remaining) {
            Ok(_) => return Ok(started.elapsed().as_millis().max(1)),
            Err(e) => {
                reason = match e.kind() {
                    std::io::ErrorKind::ConnectionRefused => "Соединение отклонено",
                    std::io::ErrorKind::TimedOut => TIMEOUT,
                    _ => "Не удалось подключиться",
                }
            }
        }
    }
    Err(reason)
}

struct Check {
    started: Instant,
    _active: Arc<()>,
    nodes: Vec<Node>,
}
struct Node {
    label: &'static str,
    rx: mpsc::Receiver<Timing>,
    result: Option<Timing>,
}
impl Check {
    fn start(c: &Cascade) -> Self {
        let started = Instant::now();
        let active = Arc::new(());
        let mut nodes = Vec::new();
        for (label, host, port) in [
            ("Мост", &c.entry_host, c.entry_port),
            ("Выход", &c.exit_host, c.exit_port),
        ] {
            if host.trim().is_empty() {
                continue;
            }
            let host = host.clone();
            let guard = Arc::downgrade(&active);
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let value = measure(&host, port, started, guard);
                let _ = tx.send(if started.elapsed() >= TCP_LIMIT {
                    Err(TIMEOUT)
                } else {
                    value
                });
            });
            nodes.push(Node {
                label,
                rx,
                result: None,
            });
        }
        Self {
            started,
            _active: active,
            nodes,
        }
    }
    fn poll(&mut self) {
        for node in &mut self.nodes {
            if node.result.is_some() {
                continue;
            }
            node.result = match node.rx.try_recv() {
                Ok(value) => Some(value),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("Проверка прервана")),
                Err(_) if self.started.elapsed() >= TCP_LIMIT => Some(Err(TIMEOUT)),
                Err(_) => None,
            };
        }
    }
    fn pending(&self) -> bool {
        self.nodes.iter().any(|n| n.result.is_none())
    }
    fn success(&self) -> bool {
        !self.nodes.is_empty() && self.nodes.iter().all(|n| matches!(n.result, Some(Ok(_))))
    }
}

fn check_ui(ui: &mut egui::Ui, c: &Cascade, check: &mut Option<Check>, ask: &mut bool) {
    if c.entry_host.trim().is_empty() && c.exit_host.trim().is_empty() {
        ui.weak("В профиле нет адресов для проверки.");
        return;
    }
    if let Some(task) = check {
        task.poll();
    }
    let busy = check.as_ref().is_some_and(Check::pending);
    if ui
        .add_enabled(!busy, egui::Button::new("Проверить каскад"))
        .on_hover_text("TCP-подключение к указанным узлам с этого компьютера. До 3 секунд.")
        .clicked()
    {
        *ask = true;
    }
    if *ask {
        let prompt=crate::chrome::modal("check-cascade").show(ui.ctx(),|ui|{
            ui.set_width(390.);
            ui.strong(format!("Проверить «{}» с компьютера?",c.name));
            ui.label("Компьютер подключится к серверам каскада. Они увидят его сетевой адрес. Телефон в проверке не участвует.");
            ui.horizontal(|ui|{
                if ui.button("Отмена").clicked(){*ask=false;}
                if ui.add(crate::chrome::primary("Проверить")).clicked(){
                    *ask=false;
                    *check=Some(Check::start(c));
                }
            });
        });
        if prompt.should_close() {
            *ask = false;
        }
    }
    let Some(task) = check else { return };
    if task.pending() {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        ui.spinner();
    } else {
        let summary = if task.success() {
            "Все заданные узлы доступны"
        } else {
            "Есть недоступные узлы"
        };
        ui.label(format!(
            "{summary} · {} с назад",
            task.started.elapsed().as_secs()
        ));
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
    for node in &task.nodes {
        match node.result {
            Some(Ok(ms)) => ui.label(format!("{} · {ms} мс", node.label)),
            Some(Err(error)) => ui.colored_label(
                crate::chrome::colors().warning,
                format!("{} · {error}", node.label),
            ),
            None => ui.weak(format!("{} · подключение…", node.label)),
        };
    }
    ui.weak("Проверено с компьютера. Маршрут телефона проверяется отдельно.");
}

#[derive(Default)]
pub struct Network {
    pub(super) cascades_tab: bool,
    pub(super) show_help: bool,
    check: Option<Check>,
    ask_check: bool,
    path: String,
    loaded: bool,
    error: Option<String>,
    snapshot: Snapshot,
    selected: Option<String>,
    search: String,
}

impl Network {
    pub(super) fn active_cascade_badge(&self) -> Option<(String, String)> {
        if Path::new(&self.path) != default_path() || !self.loaded {
            return None;
        }
        self.snapshot
            .cascades
            .iter()
            .find(|c| c.is_active)
            .map(|c| (c.name.clone(), c.expected_country.clone()))
    }

    pub(super) fn phone_overview(&self, serial: &str) -> PhoneOverview {
        if Path::new(&self.path) != default_path() || !self.loaded {
            return PhoneOverview::default();
        }
        let binding = self.snapshot.bindings.iter().find(|b| b.serial == serial);
        let cascade = binding.and_then(|b| {
            (b.mode != "direct")
                .then(|| {
                    self.snapshot.cascades.iter().find(|c| {
                        if b.cascade_id.is_empty() {
                            c.is_active
                        } else {
                            c.id == b.cascade_id
                        }
                    })
                })
                .flatten()
        });
        let exit = self.snapshot.exits.iter().find(|e| e.serial == serial);
        let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now());
        let cached_stale = exit.and_then(|e| {
            let updates = binding
                .map(|b| b.updated_at.as_str())
                .into_iter()
                .chain(cascade.map(|c| c.updated_at.as_str()));
            stale_reason(now, &e.checked_at, updates)
        });
        let expected_country = binding
            .map(|b| {
                if b.expected_country.is_empty() {
                    cascade.map_or("", |c| c.expected_country.as_str())
                } else {
                    b.expected_country.as_str()
                }
            })
            .unwrap_or("")
            .to_owned();
        PhoneOverview {
            slot: binding.map_or(String::new(), |b| b.slot_name.clone()),
            mode: binding.map_or(String::new(), |b| b.mode.clone()),
            cascade_name: cascade.map_or(String::new(), |c| c.name.clone()),
            expected_country,
            cached_ip: exit.map_or(String::new(), |e| e.exit_ip.clone()),
            cached_cc: exit.map_or(String::new(), |e| e.country_code.clone()),
            cached_stale,
        }
    }

    pub(super) fn profile_label(&self, serial: &str) -> String {
        if Path::new(&self.path) != default_path() || !self.loaded {
            return "—".into();
        }
        let Some(binding) = self.snapshot.bindings.iter().find(|b| b.serial == serial) else {
            return "Не выбран".into();
        };
        let mode = match binding.mode.as_str() {
            "direct" => return "Прямое подключение".into(),
            "http_proxy" => "HTTP",
            "vless_cascade" => "VLESS",
            "socks5_proxy" => "SOCKS5",
            _ => return "Неизвестный профиль".into(),
        };
        let cascade = self.snapshot.cascades.iter().find(|c| {
            if binding.cascade_id.is_empty() {
                c.is_active
            } else {
                c.id == binding.cascade_id
            }
        });
        match cascade {
            Some(c) => format!("{mode} · {}", c.name),
            None => mode.into(),
        }
    }

    pub fn refresh_main(&mut self) {
        if (self.path.is_empty() || Path::new(&self.path) == default_path())
            && default_path().is_file()
        {
            self.path = default_path().to_string_lossy().into_owned();
            self.reload();
        }
    }

    pub(super) fn header(
        &mut self,
        ui: &mut egui::Ui,
        allowed: bool,
        count: usize,
        busy: bool,
    ) -> bool {
        if !allowed {
            self.check = None;
            self.ask_check = false;
        }
        if self.path.is_empty() {
            self.path = default_path().to_string_lossy().into_owned();
            if allowed {
                self.refresh_main();
            }
        }
        let mut scan = false;
        super::chrome::toolbar(ui, |ui| {
            ui.label(RichText::new("Сеть").font(super::chrome::bold(ui, 19.)));
            if let Some((name, cc)) = self.active_cascade_badge() {
                let badge = if cc.is_empty() {
                    format!("Каскад · {name}")
                } else {
                    format!("Каскад · {name} [{cc}]")
                };
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(badge)
                                .size(12.)
                                .color(super::chrome::colors().muted),
                        )
                        .fill(super::chrome::colors().inset)
                        .stroke(egui::Stroke::new(1_f32, super::chrome::colors().line))
                        .corner_radius(6),
                    )
                    .on_hover_text(
                        "Активный каскад по умолчанию. Нажмите, чтобы открыть список серверов.",
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                    && !busy
                {
                    self.cascades_tab = true;
                }
            }
            super::chrome::trailing(ui, |ui| {
                if !self.cascades_tab && allowed && count > 0 {
                    let label = match count {
                        1 => "Проверить интернет".to_owned(),
                        2 => "Проверить оба".to_owned(),
                        n => format!("Проверить все ({n})"),
                    };
                    scan = ui
                        .add_enabled(!busy, crate::chrome::primary_if(!busy, label))
                        .clicked();
                }
                if ui
                    .button("?")
                    .on_hover_text("Как устроена сеть, каскад и автопочинка")
                    .clicked()
                {
                    self.show_help = true;
                }
                ui.add_enabled_ui(!busy, |ui| {
                    if super::chrome::segmented(
                        ui,
                        &mut self.cascades_tab,
                        &[(false, "Телефоны", None), (true, "Каскады и серверы", None)],
                    ) {
                        self.ask_check = false;
                    }
                });
            });
        });
        if self.show_help {
            let modal = crate::chrome::modal("network-help-modal").show(ui.ctx(), |ui| {
                ui.set_width(520.);
                ui.label(RichText::new("Как работает сеть в DroidHub").font(super::chrome::bold(ui, 17.)));
                ui.add_space(8.);
                ui.label("Схема движения трафика:");
                super::chrome::surface().inner_margin(10).show(ui, |ui| {
                    ui.monospace("Телефон (V2Box) → Мост (РФ) → Зарубежный сервер / Прокси → Интернет");
                });
                ui.add_space(8.);
                for (title, desc) in [
                    ("1. Каскады и серверы", "Хранят адреса моста, выхода и шаблон VLESS. Если сервер упал или сменился — просто добавьте новый профиль и сделайте его активным."),
                    ("2. Привязка телефона", "Закрепляет за каждым телефоном его слот, каскад (или прокси) и ожидаемую страну (например, DE, GB, FR)."),
                    ("3. Автопочинка", "Кнопка «Починить» сама отключает мешающий частный DNS, убирает конфликтные прокси, проверяет доступность VPS, запускает V2Box и перепроверяет внешний IP."),
                    ("4. Защита сценариев", "Перед запуском прогрева DroidHub проверяет реальный внешний IP и страну прямо с телефона. Если VPN выключен или страна не та — сценарий остановится до входа в аккаунт."),
                ] {
                    ui.strong(title);
                    ui.weak(desc);
                    ui.add_space(4.);
                }
                ui.add_space(6.);
                super::chrome::trailing(ui, |ui| {
                    if ui.add(super::chrome::primary("Понятно")).clicked() {
                        self.show_help = false;
                    }
                });
            });
            if modal.should_close() {
                self.show_help = false;
            }
        }
        ui.add_space(10.);
        scan
    }

    pub(super) fn leave_page(&mut self) {
        self.ask_check = false;
        self.show_help = false;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, allowed: bool) {
        if !allowed {
            return;
        }
        if let Some(error) = &self.error {
            ui.add_space(8.);
            ui.colored_label(
                crate::chrome::colors().error,
                "Не удалось прочитать базу сети",
            );
            ui.weak(error);
        }
        if Path::new(&self.path) != default_path() {
            ui.weak("Открыта другая база для просмотра. Редактирование и проверка телефонов используют основную базу.");
        }
        ui.add_space(10.);
        ui.collapsing(
            "Служебные сведения · база сети",
            |ui| {
                if self.loaded
                    && (!self.snapshot.bindings.is_empty() || !self.snapshot.exits.is_empty())
                {
                    ui.collapsing(
                        "Архив сохранённых привязок и выходов",
                        |ui| self.show_bindings(ui),
                    );
                }
                if self.loaded && self.cascades_tab && !self.snapshot.cascades.is_empty() {
                    ui.collapsing(
                        "Расширенная проверка серверов",
                        |ui| self.show_cascades(ui, allowed),
                    );
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Открыть основную базу").clicked() {
                        self.path = default_path().to_string_lossy().into_owned();
                        self.clear_source();
                        self.refresh_main();
                    }
                    if ui.button("Перечитать").clicked() {
                        self.reload();
                    }
                });
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut self.path)
                            .desired_width((ui.available_width() - 18.).max(200.)),
                    )
                    .changed()
                {
                    self.clear_source();
                }
            },
        );
    }
    fn clear_source(&mut self) {
        self.ask_check = false;
        self.check = None;
        self.snapshot = Snapshot::default();
        self.loaded = false;
        self.error = None;
        self.selected = None;
    }
    fn reload(&mut self) {
        self.ask_check = false;
        self.check = None;
        match load(Path::new(self.path.trim())) {
            Ok(snapshot) => {
                self.snapshot = snapshot;
                self.loaded = true;
                self.error = None;
                let keep = self
                    .selected
                    .as_deref()
                    .is_some_and(|id| self.snapshot.cascades.iter().any(|c| c.id == id));
                if !keep {
                    self.selected = self
                        .snapshot
                        .cascades
                        .iter()
                        .find(|c| c.is_active)
                        .or_else(|| self.snapshot.cascades.first())
                        .map(|c| c.id.clone());
                }
            }
            Err(error) => {
                self.snapshot = Snapshot::default();
                self.loaded = false;
                self.error = Some(error);
            }
        }
    }

    fn show_cascades(&mut self, ui: &mut egui::Ui, allowed: bool) {
        ui.add_space(10.);

        if self.snapshot.cascades.is_empty() {
            ui.weak("Каскады не найдены.");
            return;
        }
        for cascade in &self.snapshot.cascades {
            let selected = self.selected.as_deref() == Some(cascade.id.as_str());
            let mut chosen = None;
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(selected, RichText::new(&cascade.name).strong())
                    .clicked()
                {
                    chosen = Some(cascade.id.clone());
                }
                if cascade.is_active {
                    ui.colored_label(crate::chrome::colors().good, "АКТИВЕН");
                }
                ui.monospace(&cascade.protocol);
                if !cascade.expected_country.is_empty() {
                    ui.label(format!("страна {}", cascade.expected_country));
                }
                ui.weak(&cascade.updated_at);
            });
            if chosen.is_some() && !selected {
                self.check = None;
                self.ask_check = false;
                self.selected = chosen;
            }
            if self.selected.as_deref() == Some(cascade.id.as_str()) {
                ui.horizontal(|ui| {
                    ui.add_space(18.);
                    ui.vertical(|ui| {
                        ui.monospace(format!(
                            "вход {}:{} → выход {}:{}",
                            dash(&cascade.entry_host),
                            cascade.entry_port,
                            dash(&cascade.exit_host),
                            cascade.exit_port
                        ));

                        if allowed {
                            check_ui(ui, cascade, &mut self.check, &mut self.ask_check);
                        }
                    });
                });
            }
            ui.separator();
        }
    }

    fn show_bindings(&mut self, ui: &mut egui::Ui) {
        ui.add_space(10.);

        let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now());
        if !self.snapshot.exits.is_empty() {
            ui.weak("Сохранённые результаты. После переподключения USB проверьте сеть повторно.");
        }
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Серийный номер или слот")
                    .desired_width(260.),
            );
            if !self.search.is_empty() && ui.small_button("Сбросить").clicked() {
                self.search.clear();
            }
        });

        let query = self.search.trim().to_lowercase();
        let mut shown = 0;
        for binding in &self.snapshot.bindings {
            if !matches(binding, &query) {
                continue;
            }
            shown += 1;
            let exit = self
                .snapshot
                .exits
                .iter()
                .find(|state| state.serial == binding.serial);
            let cascade = self.snapshot.cascades.iter().find(|c| {
                binding.mode != "direct"
                    && if binding.cascade_id.is_empty() {
                        c.is_active
                    } else {
                        c.id == binding.cascade_id
                    }
            });
            let cascade_name = cascade.map_or("—", |c| c.name.as_str());
            let expected = if binding.expected_country.is_empty() {
                cascade.map_or("", |c| c.expected_country.as_str())
            } else {
                binding.expected_country.as_str()
            };
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(&binding.serial).strong());
                    let slot = if binding.slot_name.is_empty() {
                        "слот не задан"
                    } else {
                        binding.slot_name.as_str()
                    };
                    ui.monospace(format!("{} · {}", slot, binding.mode));
                    let country = if expected.is_empty() {
                        "страна не задана"
                    } else {
                        expected
                    };
                    ui.weak(format!(
                        "каскад: {cascade_name} · ожидается {country} · {}",
                        binding.updated_at
                    ));
                });
                ui.with_layout(
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| match exit {
                        Some(state) => {
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&state.exit_ip).monospace());
                                let country = country_label(state);
                                ui.weak(format!("{country} · {}", state.checked_at));
                                let updates = std::iter::once(binding.updated_at.as_str())
                                    .chain(cascade.map(|c| c.updated_at.as_str()));
                                if let Some(reason) = stale_reason(now, &state.checked_at, updates)
                                {
                                    ui.colored_label(crate::chrome::colors().warning, reason);
                                } else {
                                    ui.ctx().request_repaint_after(Duration::from_secs(1));
                                    if !expected.is_empty() && !state.country_code.is_empty() {
                                        ui.label(super::route::country(
                                            &state.country_code.to_ascii_uppercase(),
                                            expected,
                                        ));
                                    }
                                }
                            });
                        }
                        None => {
                            ui.weak("Нет данных о выходе");
                        }
                    },
                );
            });
            ui.separator();
        }
        for state in &self.snapshot.exits {
            if !self
                .snapshot
                .bindings
                .iter()
                .any(|b| b.serial == state.serial)
                && state.serial.to_lowercase().contains(&query)
            {
                shown += 1;
                ui.horizontal_wrapped(|ui| {
                    ui.strong(&state.serial);
                    ui.weak("Без привязки");
                    ui.monospace(&state.exit_ip);
                    ui.label(country_label(state));
                    ui.weak(&state.checked_at);
                    if let Some(reason) = stale_reason(now, &state.checked_at, std::iter::empty()) {
                        ui.colored_label(crate::chrome::colors().warning, reason);
                    } else {
                        ui.ctx().request_repaint_after(Duration::from_secs(1));
                    }
                });
            }
        }
        if shown == 0 {
            ui.weak(if self.snapshot.bindings.is_empty() {
                "Привязки не найдены."
            } else {
                "Нет совпадений по серийному номеру."
            });
        }
    }
}

fn stale_reason<'a>(
    now: chrono::DateTime<chrono::Utc>,
    checked: &str,
    updates: impl Iterator<Item = &'a str>,
) -> Option<&'static str> {
    if checked.is_empty() {
        return Some("Проверьте сеть заново");
    }
    let Ok(time) = chrono::DateTime::parse_from_rfc3339(checked) else {
        return Some("Время проверки неизвестно");
    };
    let age = now.signed_duration_since(time);
    if age < chrono::TimeDelta::zero() || age > chrono::TimeDelta::seconds(300) {
        return Some("Проверьте сеть заново");
    }
    for stamp in updates {
        match chrono::DateTime::parse_from_rfc3339(stamp) {
            Ok(updated) if updated > time => return Some("После проверки изменились настройки"),
            Err(_) => return Some("Время изменения настроек неизвестно"),
            _ => {}
        }
    }
    None
}

#[test]
fn stored_exit_requires_fresh_time_and_unchanged_profile() {
    let now = "2026-03-01T10:00:00Z".parse().unwrap();
    let fresh = "2026-03-01T11:55:00+02:00";
    assert!(stale_reason(now, fresh, ["2026-03-01T09:54:59Z"].into_iter()).is_none());
    for stale in [
        "",
        "bad",
        "2026-03-01T09:54:59.999Z",
        "2026-03-01T10:00:00.001Z",
    ] {
        assert!(stale_reason(now, stale, std::iter::empty()).is_some());
    }
    for updated in ["", "2026-03-01T09:56:00Z"] {
        assert!(stale_reason(now, fresh, [fresh, updated].into_iter()).is_some());
    }
}

fn country_label(state: &ExitState) -> String {
    let mut parts = Vec::new();
    if !state.country_name.is_empty() {
        parts.push(state.country_name.clone());
    }
    if !state.country_code.is_empty() {
        parts.push(state.country_code.clone());
    }
    if !state.city.is_empty() {
        parts.push(state.city.clone());
    }
    if parts.is_empty() {
        "страна неизвестна".to_owned()
    } else {
        parts.join(", ")
    }
}

fn dash(value: &str) -> &str {
    if value.is_empty() {
        "—"
    } else {
        value
    }
}

fn matches(binding: &Binding, query: &str) -> bool {
    query.is_empty()
        || binding.serial.to_lowercase().contains(query)
        || binding.slot_name.to_lowercase().contains(query)
}

fn load(path: &Path) -> Result<Snapshot, String> {
    if path.as_os_str().is_empty() {
        return Err("Укажите путь к базе сети.".to_owned());
    }
    if !path.is_file() {
        return Err(format!("Файл не найден: {}", path.display()));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("Не удалось открыть базу только для чтения: {e}"))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|e| format!("Не удалось задать тайм-аут 200 мс: {e}"))?;
    Ok(Snapshot {
        cascades: cascades(&conn)?,
        bindings: bindings(&conn)?,
        exits: exits(&conn)?,
    })
}

fn is_missing_table(error: &rusqlite::Error) -> bool {
    matches!(error, rusqlite::Error::SqliteFailure(_, Some(message)) if message.contains("no such table"))
}

fn cascades(conn: &Connection) -> Result<Vec<Cascade>, String> {
    // Никаких vless_template и notes.
    let mut stmt = match conn.prepare(
        "SELECT id, name, protocol, entry_host, entry_port, exit_host, exit_port,
                expected_country, is_active, updated_at
           FROM cascade_profiles
          ORDER BY is_active DESC, name COLLATE NOCASE",
    ) {
        Ok(stmt) => stmt,
        Err(error) if is_missing_table(&error) => return Ok(Vec::new()),
        Err(error) => return Err(format!("Каскады: {error}")),
    };
    let rows = stmt
        .query_map([], |row| {
            Ok(Cascade {
                id: row.get(0)?,
                name: row.get(1)?,
                protocol: row.get(2)?,
                entry_host: row.get(3)?,
                entry_port: row.get(4)?,
                exit_host: row.get(5)?,
                exit_port: row.get(6)?,
                expected_country: row.get(7)?,
                is_active: row.get::<_, i64>(8)? != 0,
                updated_at: row.get(9)?,
            })
        })
        .map_err(|error| format!("Каскады: {error}"))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| format!("Каскады: {error}"))
}

fn bindings(conn: &Connection) -> Result<Vec<Binding>, String> {
    // Никаких endpoint, vless_uri и rotation_url.
    let mut stmt = match conn.prepare(
        "SELECT serial, slot_name, mode, cascade_id, expected_country, updated_at
           FROM phone_bindings
          ORDER BY slot_name COLLATE NOCASE, serial",
    ) {
        Ok(stmt) => stmt,
        Err(error) if is_missing_table(&error) => return Ok(Vec::new()),
        Err(error) => return Err(format!("Привязки: {error}")),
    };
    let rows = stmt
        .query_map([], |row| {
            Ok(Binding {
                serial: row.get(0)?,
                slot_name: row.get(1)?,
                mode: row.get(2)?,
                cascade_id: row.get(3)?,
                expected_country: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })
        .map_err(|error| format!("Привязки: {error}"))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| format!("Привязки: {error}"))
}

fn exits(conn: &Connection) -> Result<Vec<ExitState>, String> {
    // Никаких http_proxy, wifi_ssid и last_error.
    let mut stmt = match conn.prepare(
        "SELECT serial, exit_ip, country_code, country_name, city, checked_at
           FROM phone_exit_states
          ORDER BY serial",
    ) {
        Ok(stmt) => stmt,
        Err(error) if is_missing_table(&error) => return Ok(Vec::new()),
        Err(error) => return Err(format!("Состояния выхода: {error}")),
    };
    let rows = stmt
        .query_map([], |row| {
            Ok(ExitState {
                serial: row.get(0)?,
                exit_ip: row.get(1)?,
                country_code: row.get(2)?,
                country_name: row.get(3)?,
                city: row.get(4)?,
                checked_at: row.get(5)?,
            })
        })
        .map_err(|error| format!("Состояния выхода: {error}"))?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|error| format!("Состояния выхода: {error}"))
}

fn default_path() -> PathBuf {
    super::history::storage_dir().join("network-module.sqlite3")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn fixture() -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("network-module.sqlite3");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE cascade_profiles (
                 id TEXT PRIMARY KEY, name TEXT NOT NULL, protocol TEXT NOT NULL,
                 entry_host TEXT NOT NULL, entry_port INTEGER NOT NULL,
                 exit_host TEXT NOT NULL, exit_port INTEGER NOT NULL,
                 expected_country TEXT NOT NULL, vless_template TEXT NOT NULL,
                 notes TEXT NOT NULL, is_active INTEGER NOT NULL DEFAULT 0,
                 updated_at TEXT NOT NULL);
             CREATE TABLE phone_bindings (
                 serial TEXT PRIMARY KEY, slot_name TEXT NOT NULL, mode TEXT NOT NULL,
                 cascade_id TEXT NOT NULL, endpoint TEXT NOT NULL, vless_uri TEXT NOT NULL,
                 expected_country TEXT NOT NULL, rotation_url TEXT NOT NULL,
                 updated_at TEXT NOT NULL);
             CREATE TABLE phone_exit_states (
                 serial TEXT PRIMARY KEY, exit_ip TEXT NOT NULL, country_code TEXT NOT NULL,
                 country_name TEXT NOT NULL, city TEXT NOT NULL, isp TEXT NOT NULL,
                 vpn_active INTEGER, http_proxy TEXT NOT NULL, private_dns_mode TEXT NOT NULL,
                 wifi_ssid TEXT NOT NULL, probe_method TEXT NOT NULL, checked_at TEXT NOT NULL,
                 last_error TEXT NOT NULL);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO cascade_profiles VALUES
             ('nl-1', 'Нидерланды', 'vless_cascade', 'entry.example', 443,
              'exit.example', 8443, 'NL', 'vless://SECRET-TEMPLATE', 'SECRET-NOTE', 1,
              '2026-12-16T10:00:00+00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO phone_bindings VALUES
             ('R58M123456A', 'phone-01', 'vless_cascade', 'nl-1',
              'user:SECRET@entry.example:443', 'vless://SECRET-URI', 'NL',
              'https://SECRET-ROTATION', '2026-12-16T10:01:00+00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO phone_exit_states VALUES
             ('R58M123456A', '203.0.113.7', 'NL', 'Нидерланды', 'Амстердам', 'Example ISP',
              1, 'http://SECRET:PROXY@proxy', 'off', 'SECRET-WIFI', 'http', 
              '2026-12-16T10:02:00+00:00', 'SECRET-ERROR')",
            [],
        )
        .unwrap();
        (dir, path)
    }

    #[test]
    fn reads_safe_fields_from_fixture() {
        let (_dir, path) = fixture();
        let snapshot = load(&path).unwrap();

        assert_eq!(snapshot.cascades.len(), 1);
        let cascade = &snapshot.cascades[0];
        assert_eq!(cascade.name, "Нидерланды");
        assert_eq!(cascade.protocol, "vless_cascade");
        assert_eq!(cascade.expected_country, "NL");
        assert!(cascade.is_active);
        assert_eq!(cascade.entry_port, 443);
        assert_eq!(cascade.exit_port, 8443);

        assert_eq!(snapshot.bindings.len(), 1);
        let binding = &snapshot.bindings[0];
        assert_eq!(binding.serial, "R58M123456A");
        assert_eq!(binding.cascade_id, "nl-1");
        assert!(matches(binding, &"R58M".to_lowercase()));
        assert!(matches(binding, &"phone".to_lowercase()));
        assert!(!matches(binding, &"xyz".to_lowercase()));

        assert_eq!(snapshot.exits.len(), 1);
        let exit = &snapshot.exits[0];
        assert_eq!(exit.exit_ip, "203.0.113.7");
        assert_eq!(exit.country_code, "NL");
        assert_eq!(exit.checked_at, "2026-12-16T10:02:00+00:00");
    }

    #[test]
    fn never_exposes_secrets() {
        let (_dir, path) = fixture();
        let dump = format!("{:?}", load(&path).unwrap());
        assert!(!dump.contains("SECRET"), "в снимок попали секреты: {dump}");
        assert!(!dump.contains("vless://"));
    }

    #[test]
    fn missing_file_is_not_created() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("missing.sqlite3");
        assert!(load(&path).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn database_without_tables_is_empty() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("empty.sqlite3");
        Connection::open(&path).unwrap();
        let snapshot = load(&path).unwrap();
        assert!(snapshot.cascades.is_empty());
        assert!(snapshot.bindings.is_empty());
        assert!(snapshot.exits.is_empty());
    }
    fn wait(check: &mut Check) {
        while check.pending() {
            check.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn cascade_tcp_measures_only_configured_nodes_without_sending_payload() {
        use std::{io::Read, net::TcpListener};
        let (_dir, path) = fixture();
        let mut c = load(&path).unwrap().cascades.remove(0);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        c.entry_host = "127.0.0.1".into();
        c.entry_port = listener.local_addr().unwrap().port().into();
        c.exit_host.clear();
        let mut check = Check::start(&c);
        wait(&mut check);
        assert!(check.success());
        assert_eq!(check.nodes.len(), 1);
        assert!(check.nodes[0].result.unwrap().unwrap() >= 1);
        listener.set_nonblocking(true).unwrap();
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        assert_eq!(socket.read(&mut [0]).unwrap(), 0);
        c.exit_host = "127.0.0.1".into();
        c.exit_port = 65536;
        let mut partial = Check::start(&c);
        wait(&mut partial);
        assert!(!partial.success());
        assert!(partial.nodes[0].result.unwrap().is_ok());
        assert_eq!(partial.nodes[1].result, Some(Err("Некорректный порт")));
        c.entry_host.clear();
        c.exit_host.clear();
        let empty = Check::start(&c);
        assert!(!empty.success() && !empty.pending());
    }

    #[test]
    fn tcp_rejects_malformed_hosts_and_expired_or_cancelled_requests() {
        let guard = Arc::new(());
        for host in [
            "",
            "http://127.0.0.1",
            "secret@127.0.0.1",
            "[]",
            "127.0.0.1:80",
            "host/path",
        ] {
            let err = measure(host, 80, Instant::now(), Arc::downgrade(&guard)).unwrap_err();
            assert!(matches!(err, "Некорректный адрес" | "Адрес не задан"));
        }
        assert_eq!(
            measure(
                "127.0.0.1",
                80,
                Instant::now() - TCP_LIMIT,
                Arc::downgrade(&guard)
            ),
            Err(TIMEOUT)
        );
        assert_eq!(
            measure("127.0.0.1", 80, Instant::now(), Weak::new()),
            Err("Проверка отменена")
        );
    }

    #[test]
    fn late_result_never_overwrites_timeout_or_another_source() {
        let (tx, rx) = mpsc::channel();
        let mut check = Check {
            started: Instant::now() - TCP_LIMIT,
            _active: Arc::new(()),
            nodes: vec![Node {
                label: "Мост",
                rx,
                result: None,
            }],
        };
        check.poll();
        tx.send(Ok(1)).unwrap();
        check.poll();
        assert_eq!(check.nodes[0].result, Some(Err(TIMEOUT)));
        let (_dir, path) = fixture();
        let mut panel = Network {
            check: Some(check),
            path: path.to_string_lossy().into_owned(),
            ..Default::default()
        };
        panel.reload();
        assert!(panel.loaded && panel.check.is_none());
        assert!(tx.send(Ok(1)).is_err());
        panel.clear_source();
        assert!(!panel.loaded && panel.selected.is_none() && panel.snapshot.cascades.is_empty());
    }
}
