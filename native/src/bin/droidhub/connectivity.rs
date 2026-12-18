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

#[derive(Default)]
pub struct Connectivity {
    browser: super::browser_route::Panel,
    proxy: super::proxy_ui::Panel,
    lifetime: Arc<()>,
    scope: BTreeMap<String, String>,
    pending: Option<mpsc::Receiver<(String, Report)>>,
    results: BTreeMap<String, Report>,
    times: BTreeMap<String, String>,
    batch: usize,
    completed: usize,
    online: bool,
    confirm: Option<Operation>,
    checked: BTreeMap<String, String>,
    pub refreshed: bool,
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
impl Connectivity {
    pub(super) fn phone_status(&self, ui: &mut egui::Ui, serial: &str, transport: &str) {
        let report = self
            .results
            .get(serial)
            .filter(|_| self.checked.get(serial).is_some_and(|t| t == transport));
        for title in ["Профиль", "Внешний IP"] {
            if let Some(step) = report.and_then(|r| r.steps.iter().find(|step| step.title == title))
            {
                let text = if title == "Внешний IP"
                    && step.level != Level::Warning
                    && step.level != Level::Error
                {
                    step.message.split(" · ").next().unwrap_or("—")
                } else {
                    match step.level {
                        Level::Ok => "Совпадает",
                        Level::Info => "Сведения",
                        Level::Warning => "Проверить",
                        Level::Error => "Ошибка",
                    }
                };
                ui.label(text).on_hover_text(&step.message);
            } else {
                ui.weak("—");
            }
        }
        ui.label(
            report
                .and_then(|_| self.times.get(serial))
                .map_or("—", String::as_str),
        );
    }
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some() || self.browser.busy() || self.proxy.busy()
    }
    pub(super) fn check_all(
        &mut self,
        targets: &BTreeMap<String, String>,
        selected: &BTreeMap<String, String>,
    ) {
        if targets.is_empty() || self.busy() {
            return;
        }
        *self = Self {
            scope: selected.clone(),
            ..Self::default()
        };
        self.start(targets.clone(), Operation::Online);
    }
    pub(super) fn reveal_proxy(&mut self, selected: &BTreeMap<String, String>) {
        if self.scope != *selected {
            *self = Self {
                scope: selected.clone(),
                ..Default::default()
            };
        }
        self.proxy.reveal();
    }
    fn show(
        &mut self,
        ui: &mut egui::Ui,
        selected: &BTreeMap<String, String>,
        menu: Option<Operation>,
    ) {
        if self.scope != *selected {
            *self = Self {
                scope: selected.clone(),
                ..Default::default()
            }
        }
        if self
            .proxy
            .show(ui, selected, self.pending.is_none() && !self.browser.busy())
        {
            self.results.clear();
            self.refreshed = true;
        }
        self.browser
            .show(ui, selected, self.pending.is_none() && !self.proxy.busy());
        let enabled = !self.proxy.busy()
            && !selected.is_empty()
            && self.pending.is_none()
            && !self.browser.busy();
        let mut online = enabled && menu == Some(Operation::Online);
        let mut local = enabled && menu == Some(Operation::Local);
        if enabled && menu.is_some_and(Operation::changes_state) {
            self.confirm = menu;
        }
        ui.horizontal_wrapped(|ui| {
            online |= ui
                .add_enabled(enabled, egui::Button::new("Проверить сеть"))
                .clicked();
            for (op, label) in [
                (Operation::Apply, "Применить на телефон"),
                (Operation::Rotate, "Сменить IP (Ротация)"),
            ] {
                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                    self.confirm = Some(op);
                }
            }
            local |= ui
                .add_enabled(enabled, egui::Button::new("Диагностика и починка…"))
                .on_hover_text(
                    "Сверить сеть с профилем и показать доступные действия для HTTP-прокси и DNS",
                )
                .clicked();
            if self.pending.is_some() {
                ui.spinner();
                ui.label(format!("Проверено {} из {}", self.completed, self.batch));
                if ui.button("Остановить").clicked() {
                    self.lifetime = Arc::new(());
                    self.pending = None;
                    self.refreshed = true;
                }
            }
        });
        ui.weak("Проверка сети запрашивает внешний IP через api.country.is. Диагностика выполняется локально.");
        if !enabled || local || online {
            self.confirm = None;
        }
        if let Some(op) = self.confirm {
            let action = if op == Operation::Apply {
                "Применить HTTP-прокси, прямое подключение или передать профиль VLESS и подключить VPN через V2Box"
            } else {
                "Отправить запросы по сохранённым URL ротации и проверить смену IP"
            };
            ui.label(format!("{action}? Выбрано телефонов: {}", selected.len()));
            ui.horizontal(|ui| {
                if ui.button("Подтвердить изменение").clicked() {
                    self.confirm = None;
                    self.results.clear();
                    self.start(selected.clone(), op);
                }
                if ui.button("Отмена").clicked() {
                    self.confirm = None;
                }
            });
        }
        if local || online {
            self.results.clear();
            self.start(
                selected.clone(),
                if online {
                    Operation::Online
                } else {
                    Operation::Local
                },
            );
        }
        if let Some(rx) = &self.pending {
            loop {
                match rx.try_recv() {
                    Ok((s, v)) => {
                        self.completed += 1;
                        self.times.insert(
                            s.clone(),
                            chrono::Local::now().format("%H:%M:%S").to_string(),
                        );
                        self.results.insert(s, v);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.refreshed = true;
                        self.pending = None;
                        break;
                    }
                    Err(_) => {
                        ui.ctx()
                            .request_repaint_after(std::time::Duration::from_millis(200));
                        break;
                    }
                }
            }
        }
        if !self.results.is_empty() {
            let mut retry = None;
            let can_retry = !self.busy() && self.confirm.is_none();
            let errors = self
                .results
                .values()
                .filter(|r| r.level() == Level::Error)
                .count();
            let warnings = self
                .results
                .values()
                .filter(|r| r.level() == Level::Warning)
                .count();
            ui.label(format!(
                "Отчётов {} · с ошибками {errors} · с предупреждениями {warnings}",
                self.results.len()
            ));
            egui::ScrollArea::vertical()
                .id_salt("live-net")
                .max_height(240.)
                .show(ui, |ui| {
                    for (s, report) in &self.results {
                        ui.push_id(s, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(s);
                                let label = if self.online {
                                    "Повторить с запросом IP"
                                } else {
                                    "Повторить локально"
                                };
                                if ui
                                    .add_enabled(can_retry, egui::Button::new(label))
                                    .clicked()
                                {
                                    retry = Some(s.clone());
                                }
                            });
                            if report.review_dns
                                && selected.len() == 1
                                && selected.contains_key(s)
                                && ui
                                    .add_enabled(
                                        enabled && self.pending.is_none(),
                                        egui::Button::new("Открыть настройки частного DNS"),
                                    )
                                    .clicked()
                            {
                                self.proxy.reveal();
                                ui.ctx().request_repaint();
                            }
                            if report.review_proxy
                                && selected.len() == 1
                                && selected.contains_key(s)
                                && ui
                                    .add_enabled(
                                        enabled && self.pending.is_none(),
                                        egui::Button::new("Открыть настройки HTTP-прокси"),
                                    )
                                    .clicked()
                            {
                                self.proxy.reveal();
                                ui.ctx().request_repaint();
                            }
                            for step in &report.steps {
                                let (color, status) = match step.level {
                                    Level::Ok => (crate::chrome::colors().good, "Готово"),
                                    Level::Info => (ui.visuals().text_color(), "Сведения"),
                                    Level::Warning => {
                                        (crate::chrome::colors().warning, "Проверить")
                                    }
                                    Level::Error => (crate::chrome::colors().error, "Ошибка"),
                                };
                                ui.horizontal_wrapped(|ui| {
                                    ui.colored_label(color, status);
                                    ui.strong(step.title);
                                    ui.label(&step.message);
                                });
                            }
                            ui.separator();
                        });
                    }
                });
            if let Some(s) = retry {
                if let Some(target) = self.take_retry(&s, selected) {
                    self.start(
                        target,
                        if self.online {
                            Operation::Online
                        } else {
                            Operation::Local
                        },
                    );
                    ui.ctx().request_repaint();
                }
            }
        }
    }

    fn take_retry(
        &mut self,
        serial: &str,
        selected: &BTreeMap<String, String>,
    ) -> Option<BTreeMap<String, String>> {
        if self.pending.is_some() || selected != &self.scope {
            return None;
        }
        let transport = self.checked.get(serial)?;
        self.results.remove(serial)?;
        Some(BTreeMap::from([(serial.to_owned(), transport.clone())]))
    }

    fn start(&mut self, targets: BTreeMap<String, String>, operation: Operation) {
        if self.results.is_empty() {
            self.times.clear();
            self.checked = targets.clone();
        }
        let online = operation != Operation::Local;
        self.batch = targets.len();
        self.completed = 0;
        self.online = online;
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

#[test]
fn retry_preserves_other_reports_and_rejects_replaced_transport() {
    let mut panel = Connectivity {
        scope: BTreeMap::from([("A".into(), "7".into()), ("B".into(), "8".into())]),
        results: BTreeMap::from([
            ("A".into(), Report::failure("TIMEOUT")),
            ("B".into(), Report::failure("USB_DISCONNECTED")),
        ]),
        online: true,
        ..Default::default()
    };
    let original = panel.scope.clone();
    panel.checked = original.clone();
    let mut changed = original.clone();
    changed.insert("A".into(), "9".into());
    assert!(panel.take_retry("A", &changed).is_none());
    panel.pending = Some(mpsc::channel().1);
    assert!(panel.take_retry("A", &original).is_none());
    panel.pending = None;
    assert_eq!(panel.results.len(), 2);
    assert_eq!(
        panel.take_retry("A", &original),
        Some(BTreeMap::from([("A".into(), "7".into())]))
    );
    assert!(panel.online && panel.results.contains_key("B"));
    assert!(panel.take_retry("A", &original).is_none());
}

impl super::Park {
    pub(super) fn recheck_network_selection(&mut self) {
        let size = self.network_selected.len();
        self.network_selected
            .retain(|s, t| super::park_selection::valid(&self.rows, s, t));
        if size != self.network_selected.len() {
            self.connectivity = Default::default();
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
    pub(super) fn network_phones(
        &mut self,
        ui: &mut egui::Ui,
        path: &std::path::Path,
        devices: &BTreeMap<String, String>,
        height: f32,
    ) {
        let enabled = !self.connectivity.busy();
        let mut menu = None;
        let mut edit = false;
        if devices.is_empty() {
            super::network::empty_phones(ui, height);
        } else {
            egui::ScrollArea::horizontal()
                .id_salt("network-phones")
                .show(ui, |ui| {
                    egui::Grid::new("network-usb-list")
                        .striped(true)
                        .show(ui, |ui| {
                            for title in [
                                "Телефон",
                                "Выбранный профиль",
                                "На телефоне",
                                "Интернет",
                                "Проверено",
                            ] {
                                ui.strong(title);
                            }
                            ui.end_row();
                            for (serial, t) in devices {
                                let mut checked = self.network_selected.get(serial) == Some(t);
                                let model = self
                                    .rows
                                    .iter()
                                    .find(|r| r["serial"] == serial.as_str())
                                    .and_then(|r| r["model"].as_str())
                                    .unwrap_or("—");
                                let name = self
                                    .organizer
                                    .as_ref()
                                    .map(|org| org.alias(serial))
                                    .filter(|n| !n.is_empty())
                                    .unwrap_or_else(|| serial.clone());
                                let row = ui
                                    .push_id((serial, t), |ui| {
                                        ui.add_enabled(
                                            enabled,
                                            egui::Checkbox::new(&mut checked, name),
                                        )
                                        .on_hover_text(format!("{serial} · {model} · USB {t}"))
                                    })
                                    .inner;
                                if enabled && (row.double_clicked() || row.secondary_clicked()) {
                                    self.network_selected =
                                        BTreeMap::from([(serial.clone(), t.clone())]);
                                    edit = row.double_clicked();
                                } else if row.changed() {
                                    if checked {
                                        self.network_selected.insert(serial.clone(), t.clone());
                                    } else {
                                        self.network_selected.remove(serial);
                                    }
                                }
                                if enabled {
                                    row.context_menu(|ui| {
                                        if self.network_selected.len() != 1
                                            || self.network_selected.get(serial) != Some(t)
                                        {
                                            ui.close();
                                            return;
                                        }
                                        for (label, op) in [
                                            ("Проверить сеть", Some(Operation::Online)),
                                            ("Настроить привязку…", None),
                                            ("Применить на телефон", Some(Operation::Apply)),
                                            ("Сменить IP (Ротация)", Some(Operation::Rotate)),
                                            ("Диагностика и починка…", Some(Operation::Local)),
                                        ] {
                                            if ui.button(label).clicked() {
                                                menu = op;
                                                edit = op.is_none();
                                                ui.close();
                                            }
                                        }
                                    });
                                }
                                ui.label(self.network.profile_label(serial));
                                self.connectivity.phone_status(ui, serial, t);
                                ui.end_row();
                            }
                        });
                });
        }
        self.connectivity.show(ui, &self.network_selected, menu);
        if std::mem::take(&mut self.connectivity.refreshed) {
            self.network.refresh_main();
        }
        if edit {
            if let Some(serial) = self.network_selected.keys().next() {
                self.binding_editor.open(path, serial);
            }
        }
        ui.add_enabled_ui(
            !self.connectivity.busy() && self.connectivity.confirm.is_none(),
            |ui| {
                let header = egui::CollapsingHeader::new("Настроить привязку…")
                    .open(edit.then_some(true))
                    .show(ui, |ui| {
                        self.binding_editor.show(ui, path, &self.network_selected)
                    });
                if edit {
                    header.header_response.scroll_to_me(Some(egui::Align::Min));
                }
            },
        );
        if std::mem::take(&mut self.binding_editor.saved) {
            self.network.refresh_main();
            self.connectivity = Default::default();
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
