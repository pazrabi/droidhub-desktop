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
    batch: usize,
    completed: usize,
    online: bool,
    pub refreshed: bool,
}
fn inspect(s: &str, t: &str, online: bool, lifetime: &Weak<()>) -> Result<Report, &'static str> {
    let session = Session::open()?;
    let device = Device::new(s, t);
    let path = super::history::storage_dir().join("network-module.sqlite3");
    super::route::inspect(&path, s, online, |step| {
        if lifetime.upgrade().is_none() {
            return Err("Проверка остановлена");
        }
        session.check()?;
        let data = device.read_in_session(step, &Value::Null, Some(&session));
        session.check()?;
        if lifetime.upgrade().is_none() {
            return Err("Проверка остановлена");
        }
        data
    })
}
impl Connectivity {
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some() || self.browser.busy() || self.proxy.busy()
    }
    pub(super) fn check_all(&mut self, targets: &BTreeMap<String, String>) {
        if targets.is_empty() || self.busy() {
            return;
        }
        *self = Self {
            scope: targets.clone(),
            ..Self::default()
        };
        self.start(targets.clone(), false);
    }
    pub(super) fn reveal_proxy(&mut self, selected: &BTreeMap<String, String>) {
        self.scope = selected.clone();
        self.proxy.reveal();
    }
    pub fn show(&mut self, ui: &mut egui::Ui, selected: &BTreeMap<String, String>) {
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
        let mut online = false;
        let mut local = false;
        ui.horizontal_wrapped(|ui| {
            local = ui
                .add_enabled(enabled, egui::Button::new("Сверить сеть с профилем"))
                .clicked();
            online = ui
                .add_enabled(
                    enabled,
                    egui::Button::new("Проверить IP через api.country.is"),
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
        ui.weak("Сверка локальная. Проверка IP отправляет запрос с телефона и записывает результат в основную базу Desktop.");
        if local || online {
            self.results.clear();
            self.start(selected.clone(), online);
        }
        if let Some(rx) = &self.pending {
            loop {
                match rx.try_recv() {
                    Ok((s, v)) => {
                        self.completed += 1;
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
                                    .add_enabled(
                                        enabled && self.pending.is_none(),
                                        egui::Button::new(label),
                                    )
                                    .clicked()
                                {
                                    retry = Some(s.clone());
                                }
                            });
                            if report.review_dns
                                && selected.len() == 1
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
                                    Level::Ok => (egui::Color32::LIGHT_GREEN, "Готово"),
                                    Level::Info => (ui.visuals().text_color(), "Сведения"),
                                    Level::Warning => (egui::Color32::GOLD, "Проверить"),
                                    Level::Error => (egui::Color32::LIGHT_RED, "Ошибка"),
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
                    self.start(target, self.online);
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
        let transport = selected.get(serial)?;
        self.results.remove(serial)?;
        Some(BTreeMap::from([(serial.to_owned(), transport.clone())]))
    }

    fn start(&mut self, targets: BTreeMap<String, String>, online: bool) {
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
                for _ in 0..items.len().min(4) {
                    scope.spawn(|| {
                        while let Some((s, t)) =
                            items.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                        {
                            if active.upgrade().is_none() {
                                break;
                            }
                            let report =
                                inspect(s, t, online, &active).unwrap_or_else(Report::failure);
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
