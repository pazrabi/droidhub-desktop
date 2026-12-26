use super::network_actions::{self, Operation};
use super::route::{Level, Report};
use droidhub_core::usb::{Device, Session};
use eframe::egui;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{mpsc, Arc, Weak},
    thread,
};

type Targets = BTreeMap<String, String>;

#[derive(Default)]
pub struct Connectivity {
    browser: super::browser_route::Panel,
    proxy: super::proxy_ui::Panel,
    lifetime: Arc<()>,
    scope: Targets,
    pending: Option<mpsc::Receiver<(String, Report)>>,
    results: BTreeMap<String, Checked>,
    waiting: Targets,
    batch: usize,
    online: bool,
    confirm: Option<Operation>,
    requested: Targets,
    advanced: bool,
    refreshed: bool,
}
fn inspect(
    s: &str,
    t: &str,
    operation: Operation,
    lifetime: &Weak<()>,
) -> Result<Report, &'static str> {
    let session = Session::open()?;
    let device = Device::new(s, t);
    let path = super::history::storage_dir().join("network-module.sqlite3");
    network_actions::run(
        operation,
        s,
        t,
        &session,
        || lifetime.upgrade().is_some(),
        || {
            super::route::inspect(&path, s, operation != Operation::Local, |step| {
                if lifetime.upgrade().is_none() {
                    return Err("Проверка остановлена");
                }
                session.check()?;
                let data = if let Some(endpoint) = step.strip_prefix("public_ip_proxy:") {
                    device.read_in_session(
                        "public_ip_proxy",
                        &Value::from(endpoint),
                        Some(&session),
                    )
                } else {
                    device.read_in_session(step, &Value::Null, Some(&session))
                };
                session.check()?;
                if lifetime.upgrade().is_none() {
                    return Err("Проверка остановлена");
                }
                data
            })
        },
    )
}
struct Checked {
    transport: String,
    time: chrono::DateTime<chrono::Local>,
    report: Report,
    online: bool,
}
impl Checked {
    fn status(&self) -> (&'static str, Level) {
        let ip = self
            .report
            .steps
            .iter()
            .find(|step| step.title == "Внешний IP");
        if self.report.country_mismatch {
            return ("Не та страна", Level::Error);
        }
        match self.report.level() {
            Level::Error if self.report.needs_v2box_connect => ("V2Box выключен", Level::Error),
            Level::Error if ip.is_some_and(|s| s.level == Level::Error) => {
                ("Нужна починка", Level::Error)
            }
            Level::Error => ("Ошибка сети", Level::Error),
            Level::Warning => ("Нужна проверка", Level::Warning),
            _ if self.report.confirmed_ip.is_some() => ("Готов", Level::Ok),
            _ if ip.is_some() => ("Интернет доступен", Level::Ok),
            _ => ("Проверен локально", Level::Info),
        }
    }

    fn pill_kind(&self) -> super::chrome::StatusKind {
        match self.status().1 {
            Level::Ok => super::chrome::StatusKind::Good,
            Level::Warning => super::chrome::StatusKind::Warning,
            Level::Error => super::chrome::StatusKind::Error,
            Level::Info => super::chrome::StatusKind::Muted,
        }
    }

    fn timestamp(&self) -> String {
        let format = if self.time.date_naive() == chrono::Local::now().date_naive() {
            "%H:%M"
        } else {
            "%d.%m %H:%M"
        };
        self.time.format(format).to_string()
    }
}

fn level_pill_kind(level: Level) -> super::chrome::StatusKind {
    match level {
        Level::Ok => super::chrome::StatusKind::Good,
        Level::Warning => super::chrome::StatusKind::Warning,
        Level::Error => super::chrome::StatusKind::Error,
        Level::Info => super::chrome::StatusKind::Muted,
    }
}

fn hop_card(ui: &mut egui::Ui, title: &str, detail: &str, level: Level, width: f32) {
    let c = super::chrome::colors();
    let (dot, dot_color, border) = match level {
        Level::Ok => ("● ", c.good, c.line),
        Level::Warning => ("◎ ", c.warning, c.line),
        Level::Error => ("× ", c.error, c.error.gamma_multiply(0.5)),
        Level::Info => ("○ ", c.muted, c.line),
    };
    egui::Frame::new()
        .fill(c.inset)
        .stroke(egui::Stroke::new(1_f32, border))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width((width - 20.).max(95.));
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("{dot}{title}"))
                        .font(super::chrome::bold(ui, 12.5))
                        .color(if level == Level::Info {
                            c.text
                        } else {
                            dot_color
                        }),
                )
                .truncate()
                .selectable(false),
            );
            ui.add(
                egui::Label::new(egui::RichText::new(detail).size(11.5).color(
                    if level == Level::Error {
                        c.error
                    } else {
                        c.muted
                    },
                ))
                .truncate()
                .selectable(false),
            );
        });
}

fn draw_route_pipeline(
    ui: &mut egui::Ui,
    overview: &super::network::PhoneOverview,
    result: Option<&Checked>,
) {
    let report = result.map(|r| &r.report);
    let (wifi_detail, wifi_lvl) = match report.and_then(|r| r.wifi_connected) {
        Some(true) => ("Wi-Fi активен", Level::Ok),
        Some(false) => ("Wi-Fi выключен", Level::Error),
        None => ("USB подключён", Level::Info),
    };
    let (transport_title, transport_detail, transport_lvl) = match overview.mode.as_str() {
        "vless_cascade" => match report {
            Some(r) if r.vpn_is_v2box => ("V2Box", "VPN подключён", Level::Ok),
            Some(r) if r.needs_v2box_connect => ("V2Box", "VPN выключен", Level::Error),
            Some(r) if r.vpn_active == Some(true) => ("V2Box", "VPN активен", Level::Ok),
            _ => ("V2Box", "Каскад VLESS", Level::Info),
        },
        "http_proxy" => match report {
            Some(r) if r.review_proxy => ("HTTP-прокси", "Не совпадает", Level::Error),
            Some(r) if r.observed_proxy => ("HTTP-прокси", "Настроен", Level::Ok),
            _ => ("HTTP-прокси", "Режим прокси", Level::Info),
        },
        "socks5_proxy" => ("SOCKS5", "Режим SOCKS5", Level::Info),
        "direct" => match report {
            Some(r) if r.observed_proxy => ("Напрямую", "Лишний прокси", Level::Warning),
            Some(_) => ("Напрямую", "Без прокси", Level::Ok),
            None => ("Напрямую", "Без прокси", Level::Info),
        },
        _ => ("Профиль", "Не настроен", Level::Warning),
    };
    let (cascade_detail, cascade_lvl) = if overview.mode == "direct" {
        ("Не используется".to_owned(), Level::Info)
    } else if !overview.cascade_name.is_empty() {
        let lvl = if report.is_some_and(|r| r.ip_probe_failed) {
            Level::Warning
        } else if report.is_some_and(|r| r.confirmed_ip.is_some()) {
            Level::Ok
        } else {
            Level::Info
        };
        (overview.cascade_name.clone(), lvl)
    } else {
        ("Не выбран".to_owned(), Level::Warning)
    };
    let (exit_detail, exit_lvl) = if let Some(r) = report {
        if let Some(ip) = r.confirmed_ip {
            let cc = if r.exit_cc.is_empty() {
                "?"
            } else {
                &r.exit_cc
            };
            if r.country_mismatch {
                (
                    format!("{ip} · {cc} ≠ {}", r.expected_country),
                    Level::Error,
                )
            } else {
                (format!("{ip} · {cc}"), Level::Ok)
            }
        } else if r.ip_probe_failed {
            ("Нет ответа".to_owned(), Level::Error)
        } else {
            ("Не проверен".to_owned(), Level::Info)
        }
    } else if !overview.cached_ip.is_empty() {
        let cc = if overview.cached_cc.is_empty() {
            "?"
        } else {
            &overview.cached_cc
        };
        let lvl = if overview.cached_stale.is_some() {
            Level::Info
        } else {
            Level::Ok
        };
        (format!("{} · {cc}", overview.cached_ip), lvl)
    } else {
        ("Не проверен".to_owned(), Level::Info)
    };

    let avail = ui.available_width();
    let arrow_w = 18.;
    let node_w = ((avail - arrow_w * 3. - 24.) / 4.).clamp(115., 220.);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.;
        hop_card(ui, "Телефон", wifi_detail, wifi_lvl, node_w);
        ui.weak("→");
        hop_card(ui, transport_title, transport_detail, transport_lvl, node_w);
        ui.weak("→");
        hop_card(ui, "Каскад", &cascade_detail, cascade_lvl, node_w);
        ui.weak("→");
        hop_card(ui, "Выход", &exit_detail, exit_lvl, node_w);
    });
}

impl Connectivity {
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some() || self.browser.busy() || self.proxy.busy()
    }

    pub(super) fn leave_page(&mut self, allowed: bool) {
        if !allowed {
            *self = Self::default();
        } else if !self.scope.is_empty() || self.busy() || self.confirm.is_some() {
            self.select(&Targets::new());
        }
    }

    // Only completed checks belong to the phone. Pending work, tickets and
    // confirmation dialogs are tied to the selection that created them.
    fn select(&mut self, selected: &Targets) {
        *self = Self {
            scope: selected.clone(),
            results: std::mem::take(&mut self.results),
            ..Self::default()
        };
    }

    pub(super) fn reveal_proxy(&mut self, selected: &Targets) {
        if self.scope != *selected {
            self.select(selected);
        }
        self.advanced = true;
        self.proxy.reveal();
    }

    fn request(&mut self, operation: Operation, targets: &Targets) {
        if self.busy() || self.confirm.is_some() || targets.is_empty() {
            return;
        }
        if operation == Operation::Local {
            self.start(targets.clone(), operation);
        } else {
            self.requested = targets.clone();
            self.confirm = Some(operation);
        }
    }

    fn valid_request(&self, devices: &Targets) -> bool {
        !self.requested.is_empty()
            && self
                .requested
                .iter()
                .all(|(s, t)| devices.get(s) == Some(t))
    }

    fn confirmation(&mut self, ui: &mut egui::Ui, devices: &Targets, names: &Targets) {
        let Some(op) = self.confirm else { return };
        if self.busy() || !self.valid_request(devices) {
            self.confirm = None;
            self.requested.clear();
            return;
        }
        let (question, action) = match op {
            Operation::Online => ("Проверить интернет?", "Проверить"),
            Operation::Apply => ("Применить сетевой профиль?", "Применить"),
            Operation::Rotate => ("Сменить внешний IP?", "Сменить IP"),
            Operation::Repair => ("Починить сеть автоматически?", "Починить"),
            Operation::Local => return,
        };
        let mut accept = false;
        let mut cancel = false;
        let prompt=super::chrome::modal("network-request").show(ui.ctx(),|ui|{
            ui.set_width(410.);
            ui.heading(question);
            ui.add_space(4.);
            egui::ScrollArea::vertical().max_height(100.).show(ui,|ui|{
                for s in self.requested.keys(){ui.strong(names.get(s).unwrap_or(s));}
            });
            ui.add_space(4.);
            match op {
                Operation::Apply=>{ui.label("DroidHub изменит системный прокси или передаст профиль VLESS в V2Box и подключит VPN. Работа приложений может прерваться.");}
                Operation::Rotate=>{ui.label("Компьютер отправит запрос по сохранённой ссылке смены IP. Работа приложений может прерваться.");}
                Operation::Repair=>{ui.label("DroidHub сам отключит мешающий частный DNS, уберёт конфликтный прокси, проверит доступность серверов каскада, подключит V2Box и перепроверит внешний IP.");}
                _=>{}
            }
            ui.weak(if self.requested.len()==1{"Для подтверждения маршрута телефон проверит свой внешний IP и страну."}else{"Выбранные телефоны проверят свои внешние IP и страны."});
            ui.add_space(8.);
            super::chrome::trailing(ui,|ui|{
                accept=ui.add(super::chrome::primary(action)).clicked();
                cancel=ui.button("Отмена").clicked();
            });
        });
        if cancel || prompt.should_close() {
            self.confirm = None;
            self.requested.clear();
        } else if accept {
            self.confirm = None;
            let targets = std::mem::take(&mut self.requested);
            self.start(targets, op);
            ui.ctx().request_repaint();
        }
    }

    fn poll(&mut self, ui: &mut egui::Ui) {
        let Some(rx) = &self.pending else { return };
        loop {
            match rx.try_recv() {
                Ok((s, report)) => {
                    if let Some(transport) = self.waiting.remove(&s) {
                        self.results.insert(
                            s,
                            Checked {
                                transport,
                                time: chrono::Local::now(),
                                report,
                                online: self.online,
                            },
                        );
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.waiting.clear();
                    self.refreshed = true;
                    ui.ctx().request_repaint();
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(200));
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(format!(
                "Проверено {} из {}",
                self.batch - self.waiting.len(),
                self.batch
            ));
            if ui.button("Остановить").clicked() {
                self.lifetime = Arc::new(());
                self.waiting.clear();
                self.pending = None;
                self.refreshed = true;
            }
        });
    }

    fn retry(&mut self, serial: &str, selected: &Targets) -> Option<(Targets, Operation)> {
        if self.busy() || selected != &self.scope || self.confirm.is_some() {
            return None;
        }
        let checked = self.results.get(serial)?;
        if selected.get(serial) != Some(&checked.transport) {
            return None;
        }
        let op = if checked.online {
            Operation::Online
        } else {
            Operation::Local
        };
        Some((
            BTreeMap::from([(serial.to_owned(), checked.transport.clone())]),
            op,
        ))
    }

    fn start(&mut self, targets: Targets, operation: Operation) {
        for s in targets.keys() {
            self.results.remove(s);
        }
        self.batch = targets.len();
        self.waiting = targets.clone();
        self.online = operation != Operation::Local;
        self.lifetime = Arc::new(());
        let active = Arc::downgrade(&self.lifetime);

        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);

        thread::spawn(move || {
            let items: Vec<_> = targets.into_iter().collect();
            let next = std::sync::atomic::AtomicUsize::new(0);
            thread::scope(|scope| {
                for _ in 0..items
                    .len()
                    .min(if operation.changes_state() { 1 } else { 4 })
                {
                    scope.spawn(|| {
                        while let Some((s, t)) =
                            items.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                        {
                            if active.upgrade().is_none() {
                                break;
                            }
                            let report =
                                inspect(s, t, operation, &active).unwrap_or_else(Report::failure);
                            if tx.send((s.clone(), report)).is_err() {
                                break;
                            }
                        }
                    });
                }
            });
        });
    }
}

impl super::Park {
    pub(super) fn recheck_network_selection(&mut self) {
        let size = self.network_selected.len();
        self.network_selected
            .retain(|s, t| super::park_selection::valid(&self.rows, s, t));
        let devices = self.network_targets();
        self.connectivity
            .results
            .retain(|s, r| devices.get(s) == Some(&r.transport));
        if size != self.network_selected.len()
            || self
                .connectivity
                .waiting
                .iter()
                .any(|(s, t)| devices.get(s) != Some(t))
            || (self.connectivity.confirm.is_some() && !self.connectivity.valid_request(&devices))
        {
            self.connectivity.select(&self.network_selected);
            self.binding_editor = Default::default();
        }
    }

    pub(super) fn network_targets(&self) -> BTreeMap<String, String> {
        self.rows
            .iter()
            .filter(|r| r["status"] == "ready")
            .filter_map(|r| {
                Some((
                    r["serial"].as_str()?.into(),
                    r["transport"].as_str()?.into(),
                ))
            })
            .filter(|(s, t): &(String, String)| super::park_selection::valid(&self.rows, s, t))
            .collect()
    }
    pub(super) fn network_page(&mut self, ui: &mut egui::Ui, allowed: bool) {
        let devices = self.network_targets();
        let count = if self.network_selected.is_empty() {
            devices.len()
        } else {
            0
        };
        let scan = self.network.header(
            ui,
            allowed,
            count,
            self.connectivity.busy() || self.connectivity.confirm.is_some(),
        );
        egui::ScrollArea::vertical()
            .id_salt(("network", self.network.cascades_tab))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let path = super::history::storage_dir().join("network-module.sqlite3");
                if self.network.cascades_tab {
                    if allowed {
                        self.profiles.show(ui, &path);
                        if std::mem::take(&mut self.profiles.changed) {
                            self.network.refresh_main();
                            self.binding_editor = Default::default();
                            self.connectivity = Default::default();
                            ui.ctx().request_repaint();
                        }
                    } else if self.demo && self.snapshot.is_none() && self.pilot_end.is_none() {
                        self.profiles.show_demo(ui);
                    } else {
                        super::profiles::Profiles::preview(ui);
                    }
                } else {
                    self.network_phones(ui, &path, &devices, allowed, scan);
                }
                self.network.show(ui, allowed);
            });
    }

    fn network_phones(
        &mut self,
        ui: &mut egui::Ui,
        path: &std::path::Path,
        devices: &Targets,
        allowed: bool,
        scan: bool,
    ) {
        use super::chrome;
        if self.rows.is_empty() {
            chrome::surface().show(ui,|ui|{
                ui.set_width(ui.available_width());
                ui.horizontal(|ui|{
                    chrome::phone_icon(ui);
                    if !allowed {ui.label("Проверка доступна с подключённым телефоном.");}
                    else if self.error.is_some(){ui.label("Не удалось получить список телефонов. Откройте «Диагностику».");}
                    else if self.updated.is_none(){ui.spinner();ui.label("Ищем телефоны…");}
                    else {ui.label("Подключите телефон кабелем USB и разблокируйте его. Он появится здесь автоматически.");}
                });
            });
            return;
        }
        if self.connectivity.scope != self.network_selected {
            self.connectivity.select(&self.network_selected);
            self.binding_editor = Default::default();
        }
        let names: Targets = devices
            .keys()
            .map(|s| {
                let model = self
                    .rows
                    .iter()
                    .find(|r| r["serial"] == s.as_str())
                    .and_then(|r| r["model"].as_str())
                    .unwrap_or("");
                let alias = self
                    .organizer
                    .as_ref()
                    .map(|org| org.alias(s))
                    .filter(|n| !n.is_empty());
                let name = alias.unwrap_or_else(|| {
                    if model.is_empty() {
                        s.clone()
                    } else {
                        model.to_string()
                    }
                });
                (s.clone(), name)
            })
            .collect();
        let names: Targets = names
            .iter()
            .map(|(s, name)| {
                let unique = if names.values().filter(|n| *n == name).count() > 1 {
                    format!("{name} · {s}")
                } else {
                    name.clone()
                };
                (s.clone(), unique)
            })
            .collect();
        if allowed && scan {
            self.connectivity.request(Operation::Online, devices);
        }
        self.connectivity.poll(ui);
        let mut op = None;
        let mut edit = false;
        let enabled = allowed
            && !self.connectivity.busy()
            && self.connectivity.confirm.is_none()
            && !self.binding_editor.is_open();
        let previous = self.network_selected.clone();

        // Сводка здоровья сети по всему парку
        let mut ok_count = 0usize;
        let mut broken_targets = Targets::new();
        let mut unchecked_count = 0usize;
        for (serial, transport) in devices {
            if let Some(checked) = self
                .connectivity
                .results
                .get(serial)
                .filter(|r| r.transport == *transport)
            {
                let (_, lvl) = checked.status();
                if lvl == Level::Ok {
                    ok_count += 1;
                } else if lvl >= Level::Warning {
                    broken_targets.insert(serial.clone(), transport.clone());
                } else {
                    unchecked_count += 1;
                }
            } else {
                let ov = self.network.phone_overview(serial);
                if !ov.cached_ip.is_empty() && ov.cached_stale.is_none() {
                    let ok = ov.expected_country.is_empty()
                        || super::route::country(&ov.cached_cc, &ov.expected_country)
                            == "Страна совпадает";
                    if ok {
                        ok_count += 1;
                    } else {
                        broken_targets.insert(serial.clone(), transport.clone());
                    }
                } else {
                    unchecked_count += 1;
                }
            }
        }

        if allowed && !devices.is_empty() {
            chrome::surface()
                .inner_margin(egui::Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 14.;
                        ui.label(
                            egui::RichText::new(format!("USB готово: {}", devices.len()))
                                .font(chrome::bold(ui, 13.)),
                        );
                        chrome::status_pill(
                            ui,
                            &format!("Готовы: {ok_count}"),
                            if ok_count > 0 {
                                chrome::StatusKind::Good
                            } else {
                                chrome::StatusKind::Muted
                            },
                        );
                        if !broken_targets.is_empty() {
                            chrome::status_pill(
                                ui,
                                &format!("Требуют починки: {}", broken_targets.len()),
                                chrome::StatusKind::Error,
                            );
                        }
                        if unchecked_count > 0 {
                            chrome::status_pill(
                                ui,
                                &format!("Не проверены: {unchecked_count}"),
                                chrome::StatusKind::Muted,
                            );
                        }
                        chrome::trailing(ui, |ui| {
                            if !broken_targets.is_empty()
                                && ui
                                    .add_enabled(
                                        enabled,
                                        chrome::primary_if(
                                            enabled,
                                            format!(
                                                "Починить проблемные ({})",
                                                broken_targets.len()
                                            ),
                                        ),
                                    )
                                    .clicked()
                            {
                                self.connectivity
                                    .request(Operation::Repair, &broken_targets);
                            }
                        });
                    });
                });
            ui.add_space(8.);
        }

        chrome::surface().inner_margin(10).show(ui, |ui| {
            let total_w = ui.available_width().max(600.);
            ui.set_width(total_w);
            // Шапка таблицы телефонов
            let (head_rect, _) =
                ui.allocate_exact_size(egui::vec2(total_w, 30.), egui::Sense::hover());
            ui.painter()
                .rect_filled(head_rect, 6., chrome::colors().control);
            ui.painter().hline(
                head_rect.x_range(),
                head_rect.bottom(),
                egui::Stroke::new(1_f32, chrome::colors().line),
            );
            let cols = [
                ("Телефон", 0.30_f32),
                ("Профиль / Каскад", 0.27_f32),
                ("Выходной IP и страна", 0.23_f32),
                ("Статус", 0.20_f32),
            ];
            let mut hx = head_rect.left();
            for (label, frac) in cols {
                let w = total_w * frac;
                ui.painter().text(
                    egui::pos2(hx + 10., head_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    label,
                    chrome::bold(ui, 12.),
                    chrome::colors().muted,
                );
                hx += w;
            }
            ui.add_space(4.);

            for (index, row) in self.rows.iter().enumerate() {
                if index != 0 {
                    ui.separator();
                }
                let serial = row["serial"].as_str().unwrap_or("");
                let transport = row["transport"].as_str().unwrap_or("");
                let model = row["model"].as_str().unwrap_or("Телефон");
                let ready = devices.get(serial).is_some_and(|t| t == transport);
                let name = names.get(serial).map_or(model, String::as_str);
                let overview = self.network.phone_overview(serial);
                let result = self
                    .connectivity
                    .results
                    .get(serial)
                    .filter(|r| r.transport == transport);
                let (status_text, pill_kind) = if !ready {
                    (
                        match row["status"].as_str() {
                            Some("unauthorized") => "Нужно разрешение USB",
                            Some("conflict") => "Конфликт номеров",
                            Some("offline") => "Нет связи по USB",
                            _ => "Недоступен",
                        },
                        chrome::StatusKind::Warning,
                    )
                } else if !allowed {
                    ("Только просмотр", chrome::StatusKind::Muted)
                } else if self.connectivity.waiting.contains_key(serial) {
                    ("Проверяется…", chrome::StatusKind::Running)
                } else if let Some(r) = result {
                    (r.status().0, r.pill_kind())
                } else if !overview.cached_ip.is_empty() && overview.cached_stale.is_none() {
                    let ok = overview.expected_country.is_empty()
                        || super::route::country(&overview.cached_cc, &overview.expected_country)
                            == "Страна совпадает";
                    if ok {
                        ("Готов (кэш)", chrome::StatusKind::Good)
                    } else {
                        ("Не та страна", chrome::StatusKind::Error)
                    }
                } else {
                    ("Не проверен", chrome::StatusKind::Muted)
                };
                let mut selected = ready && self.network_selected.contains_key(serial);
                ui.push_id((serial, transport, index), |ui| {
                    let row_frame = if selected {
                        egui::Frame::new()
                            .fill(chrome::colors().selected.gamma_multiply(0.55))
                            .corner_radius(7)
                            .inner_margin(egui::Margin::symmetric(6, 4))
                    } else {
                        egui::Frame::new().inner_margin(egui::Margin::symmetric(6, 4))
                    };
                    row_frame.show(ui, |ui| {
                        let inner_w = total_w - 12.;
                        ui.horizontal(|ui| {
                            ui.set_min_height(48.);
                            ui.spacing_mut().item_spacing.x = 0.;
                            let check_w = if devices.len() > 1 && allowed {
                                let old = selected;
                                chrome::checkbox(ui, enabled && ready, &mut selected)
                                    .on_hover_text("Выбрать для массовой проверки или починки");
                                if selected != old {
                                    if selected {
                                        self.network_selected
                                            .insert(serial.into(), transport.into());
                                    } else {
                                        self.network_selected.remove(serial);
                                    }
                                }
                                ui.add_space(6.);
                                24.
                            } else {
                                0.
                            };
                            let col0_w = (inner_w * 0.30 - check_w).max(110.);
                            let col1_w = (inner_w * 0.27).max(100.);
                            let col2_w = (inner_w * 0.23).max(100.);
                            let col3_w = (inner_w - col0_w - check_w - col1_w - col2_w).max(100.);
                            let link = ui
                                .horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.;
                                    // Колонка 1: Телефон
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(col0_w, 42.),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.set_min_width(col0_w);
                                            ui.set_max_width(col0_w);
                                            ui.spacing_mut().item_spacing.x = 8.;
                                            chrome::phone_icon(ui);
                                            ui.vertical(|ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(name)
                                                            .font(chrome::bold(ui, 14.)),
                                                    )
                                                    .truncate()
                                                    .selectable(false),
                                                );
                                                let sub = if !overview.slot.is_empty() {
                                                    format!("{} · {model}", overview.slot)
                                                } else if model != name {
                                                    model.to_owned()
                                                } else {
                                                    serial.to_owned()
                                                };
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(sub).size(11.5).weak(),
                                                    )
                                                    .truncate()
                                                    .selectable(false),
                                                );
                                            });
                                        },
                                    );
                                    // Колонка 2: Профиль / Каскад
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(col1_w, 42.),
                                        egui::Layout::top_down(egui::Align::Min),
                                        |ui| {
                                            ui.set_min_width(col1_w);
                                            ui.set_max_width(col1_w);
                                            ui.add_space(4.);
                                            let profile_lbl = self.network.profile_label(serial);
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(profile_lbl).size(13.),
                                                )
                                                .truncate()
                                                .selectable(false),
                                            );
                                            if !overview.expected_country.is_empty() {
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(format!(
                                                            "Ожидается: {}",
                                                            overview.expected_country
                                                        ))
                                                        .size(11.5)
                                                        .weak(),
                                                    )
                                                    .truncate()
                                                    .selectable(false),
                                                );
                                            }
                                        },
                                    );
                                    // Колонка 3: Выходной IP и страна
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(col2_w, 42.),
                                        egui::Layout::top_down(egui::Align::Min),
                                        |ui| {
                                            ui.set_min_width(col2_w);
                                            ui.set_max_width(col2_w);
                                            ui.add_space(4.);
                                            if let Some(r) = result {
                                                if let Some(ip) = r.report.confirmed_ip {
                                                    let cc = if r.report.exit_cc.is_empty() {
                                                        "?"
                                                    } else {
                                                        &r.report.exit_cc
                                                    };
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(format!(
                                                                "{ip} · {cc}"
                                                            ))
                                                            .monospace()
                                                            .size(12.5),
                                                        )
                                                        .truncate()
                                                        .selectable(false),
                                                    );
                                                    let sub = if !r.report.exit_city.is_empty() {
                                                        format!(
                                                            "{} · {}",
                                                            r.report.exit_city,
                                                            r.timestamp()
                                                        )
                                                    } else {
                                                        r.timestamp()
                                                    };
                                                    ui.weak(sub);
                                                } else {
                                                    ui.colored_label(
                                                        chrome::colors().error,
                                                        "IP не подтверждён",
                                                    );
                                                    ui.weak(r.timestamp());
                                                }
                                            } else if !overview.cached_ip.is_empty() {
                                                let cc = if overview.cached_cc.is_empty() {
                                                    "?"
                                                } else {
                                                    &overview.cached_cc
                                                };
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(format!(
                                                            "{} · {cc}",
                                                            overview.cached_ip
                                                        ))
                                                        .monospace()
                                                        .size(12.5)
                                                        .color(chrome::colors().muted),
                                                    )
                                                    .truncate()
                                                    .selectable(false),
                                                );
                                                ui.weak(
                                                    overview
                                                        .cached_stale
                                                        .unwrap_or("Из последней проверки"),
                                                );
                                            } else {
                                                ui.weak("—");
                                            }
                                        },
                                    );
                                    // Колонка 4: Статус
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(col3_w, 42.),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.set_min_width(col3_w);
                                            ui.set_max_width(col3_w);
                                            ui.spacing_mut().item_spacing.x = 8.;
                                            chrome::status_pill(ui, status_text, pill_kind);
                                            chrome::trailing(ui, |ui| {
                                                if ready && allowed {
                                                    let (rect, _) = ui.allocate_exact_size(
                                                        egui::vec2(14., 14.),
                                                        egui::Sense::hover(),
                                                    );
                                                    let c = rect.center();
                                                    let stroke = egui::Stroke::new(
                                                        1.5_f32,
                                                        chrome::colors().muted,
                                                    );
                                                    let pts = if selected {
                                                        vec![
                                                            c + egui::vec2(-3.5, -1.5),
                                                            c + egui::vec2(0., 2.5),
                                                            c + egui::vec2(3.5, -1.5),
                                                        ]
                                                    } else {
                                                        vec![
                                                            c + egui::vec2(-1.5, -3.5),
                                                            c + egui::vec2(2.5, 0.),
                                                            c + egui::vec2(-1.5, 3.5),
                                                        ]
                                                    };
                                                    ui.painter()
                                                        .add(egui::Shape::line(pts, stroke));
                                                }
                                            });
                                        },
                                    );
                                })
                                .response;
                            if !(ready && enabled) {
                                return;
                            }
                            let link = link
                                .interact(egui::Sense::click())
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(format!("{serial} · USB {transport}"));
                            if link.clicked() || link.secondary_clicked() {
                                if selected
                                    && self.network_selected.len() == 1
                                    && !link.secondary_clicked()
                                    && !link.double_clicked()
                                {
                                    self.network_selected.clear();
                                } else {
                                    self.network_selected =
                                        Targets::from([(serial.into(), transport.into())]);
                                    edit = link.double_clicked();
                                }
                            }
                            link.context_menu(|ui| {
                                if self.network_selected.len() != 1
                                    || !self.network_selected.contains_key(serial)
                                {
                                    ui.close();
                                    return;
                                }
                                for (label, operation) in [
                                    ("Проверить интернет", Some(Operation::Online)),
                                    ("Починить автоматически", Some(Operation::Repair)),
                                    ("Настроить профиль…", None),
                                    ("Применить профиль…", Some(Operation::Apply)),
                                    ("Сменить IP…", Some(Operation::Rotate)),
                                    ("Проверить локально", Some(Operation::Local)),
                                ] {
                                    if ui.button(label).clicked() {
                                        op = operation;
                                        edit = op.is_none();
                                        ui.close();
                                    }
                                }
                            });
                        });
                    });
                    if !ready {
                        match row["status"].as_str() {
                            Some("unauthorized") => {
                                ui.weak("Разблокируйте телефон и подтвердите запрос на экране.");
                            }
                            Some("offline") => {
                                ui.weak("Проверьте кабель и разблокируйте телефон.");
                            }
                            Some("conflict") => {
                                ui.weak(format!(
                                    "{serial} · Оставьте подключённым один из этих телефонов."
                                ));
                            }
                            _ => {}
                        }
                    }
                });
            }
        });
        if !allowed {
            return;
        }
        if self.network_selected != previous {
            self.connectivity.select(&self.network_selected);
            self.binding_editor = Default::default();
        }
        if !self.network_selected.is_empty() {
            if let Some(operation) = op {
                self.connectivity.request(operation, &self.network_selected);
            }
            self.network_details(ui, path, &names, edit);
        }
        self.connectivity.confirmation(ui, devices, &names);
        if std::mem::take(&mut self.connectivity.refreshed) {
            self.network.refresh_main();
        }
    }

    fn network_details(
        &mut self,
        ui: &mut egui::Ui,
        path: &std::path::Path,
        names: &Targets,
        mut edit: bool,
    ) {
        use super::chrome;
        let selected = &self.network_selected;
        let single = selected.len() == 1;
        let enabled = !self.connectivity.busy()
            && self.connectivity.confirm.is_none()
            && !self.binding_editor.is_open();
        let mut retry = None;
        let mut review = false;
        let mut operation = None;
        let single_serial = single.then(|| selected.first_key_value().unwrap().0.clone());
        let needs_repair = selected.keys().any(|s| {
            self.connectivity
                .results
                .get(s)
                .is_some_and(|r| r.report.can_auto_repair() || r.report.level() >= Level::Warning)
        });

        ui.add_space(10.);
        chrome::surface().show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Заголовок карточки и главная панель действий
            chrome::toolbar(ui, |ui| {
                if let Some(serial) = &single_serial {
                    ui.label(
                        egui::RichText::new(&names[serial]).font(chrome::bold(ui, 16.)),
                    );
                    if let Some(res) = self.connectivity.results.get(serial) {
                        chrome::status_pill(ui, res.status().0, res.pill_kind());
                    }
                } else {
                    ui.label(
                        egui::RichText::new(format!("Выбрано телефонов: {}", selected.len()))
                            .font(chrome::bold(ui, 16.)),
                    );
                }
                chrome::trailing(ui, |ui| {
                    if needs_repair {
                        if ui
                            .add_enabled(
                                enabled,
                                chrome::primary_if(enabled, "Починить автоматически"),
                            )
                            .clicked()
                        {
                            operation = Some(Operation::Repair);
                        }
                        if ui
                            .add_enabled(enabled, egui::Button::new("Проверить IP"))
                            .clicked()
                        {
                            operation = Some(Operation::Online);
                        }
                    } else {
                        if ui
                            .add_enabled(
                                enabled,
                                chrome::primary_if(enabled, "Проверить IP и страну"),
                            )
                            .clicked()
                        {
                            operation = Some(Operation::Online);
                        }
                        if ui
                            .add_enabled(enabled, egui::Button::new("Починить"))
                            .on_hover_text(
                                "Проверит DNS, прокси, серверы каскада, подключит V2Box и сверит IP",
                            )
                            .clicked()
                        {
                            operation = Some(Operation::Repair);
                        }
                    }
                    if single
                        && ui
                            .add_enabled(enabled, egui::Button::new("Настроить…"))
                            .clicked()
                    {
                        edit = true;
                    }
                    if ui
                        .add_enabled(enabled, egui::Button::new("Применить"))
                        .on_hover_text("Отправить VLESS в V2Box и включить VPN (или применить HTTP-прокси)")
                        .clicked()
                    {
                        operation = Some(Operation::Apply);
                    }
                    if ui
                        .add_enabled(enabled, egui::Button::new("Сменить IP"))
                        .on_hover_text("Вызвать URL ротации IP и подтвердить новый адрес")
                        .clicked()
                    {
                        operation = Some(Operation::Rotate);
                    }
                });
            });

            // Визуальная схема маршрута для выбранного телефона
            if let Some(serial) = &single_serial {
                let overview = self.network.phone_overview(serial);
                let result = self.connectivity.results.get(serial);
                ui.add_space(10.);
                draw_route_pipeline(ui, &overview, result);
            }

            // Пошаговый чеклист диагностики / починки
            for serial in selected.keys() {
                let result = self.connectivity.results.get(serial);
                ui.push_id(serial, |ui| {
                    if !single {
                        ui.add_space(6.);
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&names[serial]);
                            if let Some(res) = result {
                                chrome::status_pill(ui, res.status().0, res.pill_kind());
                            }
                            if result.is_some()
                                && ui
                                    .add_enabled(enabled, egui::Button::new("Повторить"))
                                    .clicked()
                            {
                                retry = Some(serial.clone());
                            }
                        });
                    }
                    if let Some(result) = result {
                        let report = &result.report;
                        if let Some(cause) = report
                            .steps
                            .iter()
                            .rev()
                            .find(|s| s.title == "Причина сбоя" || s.title == "Автопочинка · Серверы")
                        {
                            ui.add_space(8.);
                            let c = chrome::colors();
                            egui::Frame::new()
                                .fill(c.error.gamma_multiply(0.10))
                                .stroke(egui::Stroke::new(1_f32, c.error.gamma_multiply(0.45)))
                                .corner_radius(8)
                                .inner_margin(egui::Margin::symmetric(12, 9))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        egui::RichText::new(cause.title)
                                            .font(chrome::bold(ui, 13.))
                                            .color(c.error),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&cause.message).color(c.text),
                                        )
                                        .wrap(),
                                    );
                                });
                        }
                        ui.add_space(10.);
                        ui.separator();
                        ui.add_space(6.);
                        egui::Grid::new(("network-checklist", serial))
                            .num_columns(2)
                            .spacing([16., 6.])
                            .show(ui, |ui| {
                                for step in &report.steps {
                                    if step.title == "Причина сбоя" {
                                        continue;
                                    }
                                    chrome::status_pill(
                                        ui,
                                        step.title,
                                        level_pill_kind(step.level),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&step.message).color(
                                                if step.level == Level::Error {
                                                    chrome::colors().error
                                                } else {
                                                    chrome::colors().text
                                                },
                                            ),
                                        )
                                        .wrap(),
                                    );
                                    ui.end_row();
                                }
                            });
                        if single
                            && (report.review_proxy || report.review_dns)
                            && ui
                                .add_enabled(
                                    enabled,
                                    egui::Button::new("Открыть ручные настройки прокси и DNS"),
                                )
                                .clicked()
                        {
                            review = true;
                        }
                    } else if single {
                        ui.add_space(6.);
                        ui.weak("Нажмите «Проверить IP и страну» для подтверждения маршрута или «Настроить…» для выбора каскада.");
                    }
                });
            }

            if review {
                self.connectivity.reveal_proxy(selected);
            }
            if single {
                if edit {
                    let serial = single_serial.as_deref().unwrap();
                    let label = names.get(serial).map_or(serial, String::as_str);
                    self.binding_editor.open_named(path, serial, label);
                }
                ui.add_space(8.);
                let expert = egui::CollapsingHeader::new("Инструменты эксперта")
                    .open(self.connectivity.advanced.then_some(true))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(
                                    enabled,
                                    egui::Button::new("Проверить локально (без интернета)"),
                                )
                                .clicked()
                            {
                                operation = Some(Operation::Local);
                            }
                        });
                        ui.add_space(4.);
                        let panel = &mut self.connectivity;
                        if panel.proxy.show(
                            ui,
                            selected,
                            panel.pending.is_none()
                                && !panel.browser.busy()
                                && panel.confirm.is_none(),
                        ) {
                            for serial in selected.keys() {
                                panel.results.remove(serial);
                            }
                            panel.refreshed = true;
                        }
                        panel.browser.show(
                            ui,
                            selected,
                            panel.pending.is_none()
                                && !panel.proxy.busy()
                                && panel.confirm.is_none(),
                        );
                    });
                self.connectivity.advanced = expert.openness > 0.5;
            }
        });

        // Модальное окно настройки привязки (открывается поверх)
        self.binding_editor.show(ui, path, selected);
        if std::mem::take(&mut self.binding_editor.saved) {
            for serial in selected.keys() {
                self.connectivity.results.remove(serial);
            }
            self.connectivity.refreshed = true;
            if let Some(serial) = self.binding_editor.auto_apply_serial.take() {
                if let Some(transport) = selected.get(&serial) {
                    let targets = Targets::from([(serial, transport.clone())]);
                    self.connectivity.start(targets, Operation::Apply);
                }
            }
        }

        if let Some(op) = operation {
            self.connectivity.request(op, selected);
        }
        if let Some(serial) = retry {
            if let Some((targets, op)) = self.connectivity.retry(&serial, selected) {
                self.connectivity.request(op, &targets);
            }
        }
    }
}

#[test]
fn replacing_a_network_target_cancels_confirmation_without_changing_park() {
    let mut park = super::Park::default();
    park.selected.insert("A".into(), "1".into());
    park.network_selected.insert("B".into(), "2".into());
    park.connectivity.confirm = Some(Operation::Rotate);
    park.rows = vec![serde_json::json!({"serial":"B","transport":"3","status":"ready","usb":"1"})];
    park.recheck_network_selection();
    assert!(park.network_selected.is_empty());
    assert!(park.connectivity.confirm.is_none());
    assert_eq!(park.selected["A"], "1");
}

#[test]
fn network_header_targets_only_unambiguous_ready_devices() {
    let mut park = super::Park::default();
    for (serial, transport, status) in [
        ("A", "1", "ready"),
        ("B", "2", "offline"),
        ("C", "3", "ready"),
        ("C", "4", "ready"),
        ("D", "5", "ready"),
        ("E", "5", "ready"),
    ] {
        park.rows.push(
            serde_json::json!({"serial":serial,"transport":transport,"status":status,"usb":"1"}),
        );
    }
    assert_eq!(
        park.network_targets(),
        BTreeMap::from([("A".into(), "1".into())])
    );
}
