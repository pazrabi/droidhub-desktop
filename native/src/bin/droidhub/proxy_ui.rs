use droidhub_core::proxy::{prepare, Action, DnsPlan, Plan as ProxyPlan};
use eframe::egui;
use std::{collections::BTreeMap, thread, time::Duration};

enum Plan {
    Proxy(Box<ProxyPlan>),
    Dns(DnsPlan),
}
impl Plan {
    fn expired(&self) -> bool {
        match self {
            Self::Dns(p) => p.expired(),
            Self::Proxy(p) => p.expired(),
        }
    }
    fn execute(self) -> Result<&'static str, &'static str> {
        match self {
            Self::Dns(p) => p.execute(),
            Self::Proxy(p) => p.execute(),
        }
    }
}
enum Outcome {
    Ready(Plan),
    Done(&'static str),
}
#[derive(Default)]
pub(super) struct Panel {
    reveal: bool,
    task: Option<thread::JoinHandle<Result<Outcome, &'static str>>>,
    plan: Option<Plan>,
    message: Option<Result<&'static str, &'static str>>,
}
impl Panel {
    pub(super) fn reveal(&mut self) {
        self.reveal = true;
    }
    pub(super) fn busy(&self) -> bool {
        self.task.is_some() || self.plan.is_some()
    }
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        selected: &BTreeMap<String, String>,
        enabled: bool,
    ) -> bool {
        // Connectivity drops this entire panel on every selection or page change.
        let mut refresh = false;
        if self.task.as_ref().is_some_and(|job| job.is_finished()) {
            let result = self
                .task
                .take()
                .unwrap()
                .join()
                .unwrap_or(Err("Операция прервана. Сверьте состояние телефона."));
            match result {
                Ok(Outcome::Ready(plan)) => self.plan = Some(plan),
                Ok(Outcome::Done(msg)) => {
                    self.message = Some(Ok(msg));
                    refresh = true;
                }
                Err(e) => {
                    self.message = Some(Err(e));
                    refresh = true;
                }
            }
        }
        if self.plan.as_ref().is_some_and(Plan::expired) || (!enabled && self.plan.is_some()) {
            self.plan = None;
            self.message = Some(Err("Подтверждение устарело. Подготовьте действие заново."));
        }
        let reveal = std::mem::take(&mut self.reveal);
        let section = egui::CollapsingHeader::new("HTTP-прокси и частный DNS Android")
            .open(reveal.then_some(true))
            .show(ui, |ui| self.controls(ui, selected, enabled));
        if reveal {
            section.header_response.scroll_to_me(Some(egui::Align::Min));
        }
        if self.task.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(150));
        }
        refresh
    }
    fn controls(&mut self, ui: &mut egui::Ui, selected: &BTreeMap<String, String>, enabled: bool) {
        if selected.len() != 1 {
            ui.weak("Выберите один USB-телефон в таблице.");
            return;
        }
        let (s, t) = selected.first_key_value().unwrap();
        ui.monospace(format!("{s} · USB {t}"));
        if self.task.is_some() {
            ui.spinner();
            return;
        }
        if let Some(plan) = &self.plan {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
            match plan {
                Plan::Dns(_) => {
                    ui.strong("Отключить частный DNS на выбранном телефоне?");
                    ui.weak("Android перестанет требовать шифрование DNS. Имя провайдера останется в настройках. Вернуть ручной режим можно в настройках Android.");
                }
                Plan::Proxy(plan) => {
                    ui.label(plan.description());
                    ui.weak("Изменится маршрут трафика приложений, использующих системный прокси. VPN останется без изменений.");
                }
            }
            ui.horizontal(|ui| {
                if ui.button("Подтвердить изменение").clicked() {
                    let plan = self.plan.take().unwrap();
                    self.task = Some(thread::spawn(move || plan.execute().map(Outcome::Done)));
                } else if ui.button("Отмена").clicked() {
                    self.plan = None;
                }
            });
            return;
        }
        ui.horizontal_wrapped(|ui| {
            for (action, title) in [
                (Action::Apply, "Применить привязку"),
                (Action::Clear, "Отключить HTTP-прокси"),
                (Action::Restore, "Восстановить прежний"),
                (Action::Read, "Сверить состояние"),
            ] {
                if ui
                    .add_enabled(enabled && !self.busy(), egui::Button::new(title))
                    .clicked()
                {
                    let (s, t) = (s.clone(), t.clone());
                    self.message = None;
                    self.task = Some(thread::spawn(move || {
                        let plan = prepare(&s, &t, action)?;
                        if action == Action::Read {
                            plan.execute().map(Outcome::Done)
                        } else {
                            Ok(Outcome::Ready(Plan::Proxy(Box::new(plan))))
                        }
                    }));
                }
            }
        });
        ui.weak("Используется привязка основной базы. После изменения проверьте сеть повторно. Сверка не отправляет команду изменения.");
        ui.horizontal_wrapped(|ui| {
            for (write, label) in [(true, "Отключить частный DNS…"), (false, "Сверить DNS")]
            {
                if ui
                    .add_enabled(enabled && !self.busy(), egui::Button::new(label))
                    .clicked()
                {
                    let (s, t) = (s.clone(), t.clone());
                    self.message = None;
                    self.task = Some(thread::spawn(move || {
                        if write {
                            Ok(Outcome::Ready(Plan::Dns(DnsPlan::prepare(&s, &t)?)))
                        } else {
                            DnsPlan::reconcile(&s, &t).map(Outcome::Done)
                        }
                    }));
                }
            }
        });
        ui.weak("Отключение доступно только для вручную заданного DNS. Сверка читает режим без повторной записи.");
        if let Some(msg) = self.message {
            match msg {
                Ok(text) => ui.label(text),
                Err(text) => ui.colored_label(crate::chrome::colors().warning, text),
            };
        }
    }
}
