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
        match self.report.level() {
            Level::Error if ip.is_some_and(|s| s.level == Level::Error) => {
                ("Проверьте интернет", Level::Error)
            }
            Level::Error => ("Ошибка проверки", Level::Error),
            Level::Warning => ("Нужна проверка", Level::Warning),
            _ if ip.is_some() => ("Интернет доступен", Level::Ok),
            _ => ("Сеть проверена локально", Level::Info),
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

fn color(level: Level) -> egui::Color32 {
    let c = super::chrome::colors();
    match level {
        Level::Error => c.error,
        Level::Warning => c.warning,
        Level::Ok => c.good,
        Level::Info => c.muted,
    }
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
            Operation::Local => return,
        };
        let mut accept = false;
        let mut cancel = false;
        let prompt=super::chrome::modal("network-request").show(ui.ctx(),|ui|{
            ui.set_width(390.);
            ui.heading(question);
            egui::ScrollArea::vertical().max_height(100.).show(ui,|ui|{
                for s in self.requested.keys(){ui.strong(names.get(s).unwrap_or(s));}
            });
            match op {
                Operation::Apply=>{ui.label("DroidHub изменит системный прокси или передаст профиль VLESS в V2Box и подключит VPN. Работа приложений может прерваться.");}
                Operation::Rotate=>{ui.label("Компьютер отправит запрос по сохранённой ссылке смены IP. Работа приложений может прерваться.");}
                _=>{}
            }
            ui.label(if self.requested.len()==1{"Сервис api.country.is увидит внешний IP телефона."}else{"Сервис api.country.is увидит внешние IP выбранных телефонов."});
            ui.horizontal(|ui|{
                cancel=ui.button("Отмена").clicked();
                accept=ui.add(super::chrome::primary(action)).clicked();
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
        let enabled = allowed && !self.connectivity.busy() && self.connectivity.confirm.is_none();
        let previous = self.network_selected.clone();
        chrome::surface().show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (index, row) in self.rows.iter().enumerate() {
                if index != 0 {
                    ui.separator();
                }
                let serial = row["serial"].as_str().unwrap_or("");
                let transport = row["transport"].as_str().unwrap_or("");
                let model = row["model"].as_str().unwrap_or("Телефон");
                let ready = devices.get(serial).is_some_and(|t| t == transport);
                let name = names.get(serial).map_or(model, String::as_str);
                let result = self
                    .connectivity
                    .results
                    .get(serial)
                    .filter(|r| r.transport == transport);
                let (status, level) = if !ready {
                    (
                        match row["status"].as_str() {
                            Some("unauthorized") => "Разрешите отладку по USB",
                            Some("conflict") => "Совпадают номера телефонов",
                            Some("offline") => "Нет связи по USB",
                            _ => "Проверка недоступна",
                        },
                        Level::Warning,
                    )
                } else if !allowed {
                    ("Только просмотр", Level::Info)
                } else if self.connectivity.waiting.contains_key(serial) {
                    ("Идёт проверка…", Level::Info)
                } else {
                    result.map_or(("Ещё не проверяли", Level::Info), Checked::status)
                };
                let mut selected = ready && self.network_selected.contains_key(serial);
                ui.push_id((serial, transport, index), |ui| {
                    ui.horizontal(|ui| {
                        ui.set_min_height(50.);
                        if devices.len() > 1 && allowed {
                            let old = selected;
                            chrome::checkbox(ui, enabled && ready, &mut selected)
                                .on_hover_text("Выбрать для общей проверки");
                            if selected != old {
                                if selected {
                                    self.network_selected
                                        .insert(serial.into(), transport.into());
                                } else {
                                    self.network_selected.remove(serial);
                                }
                            }
                        }
                        let link = ui
                            .horizontal(|ui| {
                                chrome::phone_icon(ui);
                                let width = (ui.available_width() - 255.).max(60.);
                                ui.allocate_ui_with_layout(
                                    egui::vec2(width, 0.),
                                    egui::Layout::top_down(egui::Align::Min),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(name)
                                                    .font(chrome::bold(ui, 15.)),
                                            )
                                            .truncate()
                                            .selectable(false),
                                        );
                                        if model != name {
                                            ui.add(
                                                egui::Label::new(egui::RichText::new(model).weak())
                                                    .truncate()
                                                    .selectable(false),
                                            );
                                        }
                                    },
                                );
                                chrome::trailing(ui, |ui| {
                                    if ready && allowed {
                                        ui.label(if selected { "⌄" } else { "›" });
                                    }
                                    ui.vertical(|ui| {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(status).color(color(level)),
                                            )
                                            .selectable(false),
                                        );
                                        if let Some(result) = result {
                                            ui.weak(result.timestamp());
                                        }
                                    });
                                });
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
        let enabled = !self.connectivity.busy() && self.connectivity.confirm.is_none();
        let mut retry = None;
        let mut review = false;
        let mut operation = None;
        ui.add_space(6.);
        chrome::surface().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                if single {
                    ui.strong(&names[selected.first_key_value().unwrap().0]);
                } else {
                    ui.strong(format!("Выбрано телефонов · {}", selected.len()));
                }
                if ui
                    .add_enabled(enabled, chrome::primary_if(enabled, "Проверить интернет"))
                    .clicked()
                {
                    operation = Some(Operation::Online);
                }
                if ui
                    .add_enabled(
                        enabled,
                        egui::Button::selectable(self.connectivity.advanced, "Дополнительно"),
                    )
                    .clicked()
                {
                    self.connectivity.advanced = !self.connectivity.advanced;
                }
            });
            for serial in selected.keys() {
                let result = self.connectivity.results.get(serial);
                ui.push_id(serial, |ui| {
                    if !single {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&names[serial]);
                            if result.is_some()
                                && ui
                                    .add_enabled(enabled, egui::Button::new("Повторить"))
                                    .clicked()
                            {
                                retry = Some(serial.clone());
                            }
                        });
                    }
                    egui::Grid::new("network-summary")
                        .num_columns(2)
                        .spacing([20., 5.])
                        .show(ui, |ui| {
                            ui.weak("Профиль");
                            ui.label(self.network.profile_label(serial));
                            ui.end_row();
                            for (title, label) in [
                                ("Сеть Android", "Сеть телефона"),
                                ("Внешний IP", "Внешний IP"),
                                ("HTTP-прокси", "Прокси"),
                            ] {
                                let Some(step) = result
                                    .and_then(|r| r.report.steps.iter().find(|s| s.title == title))
                                else {
                                    continue;
                                };
                                ui.weak(label);
                                ui.add(egui::Label::new(&step.message).wrap());
                                ui.end_row();
                            }
                        });
                    if let Some(result) = result {
                        let report = &result.report;
                        for step in &report.steps {
                            if step.level >= Level::Warning
                                && !matches!(
                                    step.title,
                                    "Сеть Android" | "Внешний IP" | "HTTP-прокси"
                                )
                            {
                                ui.colored_label(color(step.level), &step.message);
                            }
                        }
                        if single
                            && (report.review_proxy || report.review_dns)
                            && ui
                                .add_enabled(
                                    enabled,
                                    egui::Button::new("Проверить настройки прокси и DNS"),
                                )
                                .clicked()
                        {
                            review = true;
                        }
                        ui.collapsing("Подробный отчёт", |ui| {
                            for step in &report.steps {
                                ui.horizontal_wrapped(|ui| {
                                    ui.colored_label(color(step.level), step.title);
                                    ui.label(&step.message);
                                });
                            }
                        });
                    }
                });
            }
            if review {
                self.connectivity.reveal_proxy(selected);
            }
            if edit {
                self.connectivity.advanced = true;
            }
            if self.connectivity.advanced {
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if single
                        && ui
                            .add_enabled(enabled, egui::Button::new("Настроить профиль…"))
                            .clicked()
                    {
                        edit = true;
                    }
                    for (label, op) in [
                        ("Применить профиль…", Operation::Apply),
                        ("Сменить IP…", Operation::Rotate),
                        ("Проверить локально", Operation::Local),
                    ] {
                        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                            operation = Some(op);
                        }
                    }
                });
                if single {
                    if edit {
                        self.binding_editor
                            .open(path, selected.first_key_value().unwrap().0);
                    }
                    let panel = &mut self.connectivity;
                    if panel.proxy.show(
                        ui,
                        selected,
                        panel.pending.is_none() && !panel.browser.busy() && panel.confirm.is_none(),
                    ) {
                        for serial in selected.keys() {
                            panel.results.remove(serial);
                        }
                        panel.refreshed = true;
                    }
                    panel.browser.show(
                        ui,
                        selected,
                        panel.pending.is_none() && !panel.proxy.busy() && panel.confirm.is_none(),
                    );
                    ui.add_enabled_ui(!panel.busy() && panel.confirm.is_none(), |ui| {
                        self.binding_editor.show(ui, path, selected)
                    });
                    if std::mem::take(&mut self.binding_editor.saved) {
                        for serial in selected.keys() {
                            panel.results.remove(serial);
                        }
                        panel.refreshed = true;
                    }
                }
            }
        });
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
