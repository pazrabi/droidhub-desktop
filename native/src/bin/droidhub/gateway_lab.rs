//! Isolated rehearsal. Only synthetic identifiers and a manual clock.
use eframe::egui;
#[derive(Clone, Copy, Default)]
struct Meter {
    batches: u64,
    generation: u64,
    started: u64,
    measured: u64,
}
impl Meter {
    fn new(now: u64, generation: u64) -> Self {
        Self {
            generation,
            started: now,
            measured: now,
            batches: 0,
        }
    }
    fn summary(self, now: u64, valid: bool) -> String {
        let n = self.batches;
        let age = now - self.measured;
        let fresh = if valid && age <= 15 {
            "Актуальны"
        } else {
            "Устарели"
        };
        let activity = if n == 0 {
            "—".into()
        } else {
            format!("{age} с назад")
        };
        format!("Входящие · {0} Б / {n} пак.     Исходящие · {1} Б / {n} пак.\nIPv4 · {1} Б / {n} пак.     IPv6 · {0} Б / {n} пак.\n{fresh} · {age} с     Окно · с {2} с, поколение {3}     Активность · {activity}",n*240,n*600,self.started,self.generation)
    }
}
#[derive(Clone, Default)]
struct Phone {
    client: Option<usize>,
    seen: u64,
    offline: bool,
    restarted: bool,
    blocked: bool,
    version: u64,
    meter: Meter,
    last: Option<(Meter, u64, u64)>,
}
impl Phone {
    fn issue(&self, now: u64) -> Option<&'static str> {
        if self.client.is_none() {
            Some("Без привязки")
        } else if self.offline {
            Some("Телефон вне авторизованной сети.")
        } else if self.restarted {
            Some("После перезапуска шлюза подтвердите клиента заново.")
        } else if now - self.seen > 30 {
            Some("Привязка устарела. Подтвердите клиента заново.")
        } else {
            None
        }
    }
    fn label(&self) -> &'static str {
        if self.blocked {
            "Заблокирован"
        } else {
            "Доступен"
        }
    }
    fn capture(&mut self, now: u64) {
        if self.issue(now).is_none() {
            self.last = Some((self.meter, self.version, now));
        }
    }
}
pub(super) struct Lab {
    phones: Vec<Phone>,
    selected: usize,
    client: Option<usize>,
    now: u64,
    confirm: Option<(usize, u64, bool)>,
    notice: &'static str,
}
fn client_name(id: Option<usize>) -> String {
    id.map_or("—".into(), |i| format!("CLIENT-{:02}", i + 1))
}
impl Lab {
    pub(super) fn new(count: usize) -> Self {
        Self {
            phones: vec![Phone::default(); count],
            selected: 0,
            client: None,
            now: 0,
            confirm: None,
            notice: "Выберите и подтвердите клиента Wi-Fi для каждого телефона.",
        }
    }
    fn select(&mut self, i: usize) {
        self.selected = i;
        self.client = self.phones[i].client;
        self.confirm = None;
        self.notice = "";
    }
    fn bind(&mut self) {
        let Some(c) = self.client else {
            self.notice = "Выберите клиента Wi-Fi.";
            return;
        };
        let i = self.selected;
        if self.phones[i].client.is_some_and(|id| id != c) {
            self.client = self.phones[i].client;
            self.notice = "Для другой привязки заново выберите размер парка.";
            return;
        }
        if self
            .phones
            .iter()
            .enumerate()
            .any(|(j, p)| j != i && p.client == Some(c))
        {
            self.notice = "Клиент Wi-Fi уже связан с другим телефоном.";
            return;
        }
        let p = &mut self.phones[i];
        if p.client.is_none() {
            p.meter = Meter::new(self.now, 1);
            p.version = 1;
        } else if !p.restarted && p.issue(self.now).is_some() {
            p.version += 1;
        }
        p.client = Some(c);
        p.seen = self.now;
        p.restarted = false;
        p.offline = false;
        p.capture(self.now);
        self.select(i);
    }
    fn change(&mut self) {
        let Some((i, version, block)) = self.confirm.take() else {
            return;
        };
        let p = &mut self.phones[i];
        if i != self.selected
            || p.version != version
            || p.issue(self.now).is_some()
            || p.blocked == block
        {
            self.notice = "Изменение не подтверждено.";
            return;
        }
        p.blocked = block;
        p.version += 1;
        p.capture(self.now);
        self.notice = "Правило подтверждено чтением.";
    }
    fn generate(&mut self) {
        for p in &mut self.phones {
            if p.issue(self.now).is_none() && !p.blocked {
                p.meter.batches += 1;
                p.meter.measured = self.now;
                p.capture(self.now);
            }
        }
        self.notice = "";
    }
    fn restart(&mut self) {
        for p in &mut self.phones {
            if p.client.is_some() {
                p.version += 1;
                p.restarted = true;
                p.meter = Meter::new(self.now, p.meter.generation + 1);
            }
        }
        self.confirm = None;
        self.notice = "";
    }
    pub(super) fn show(&mut self, ctx: &egui::Context) -> bool {
        let mut close = false;
        let dialog = egui::Modal::new("gateway_lab".into()).show(ctx, |ui| {
            ui.set_width(700.);
            ui.set_max_height(ctx.screen_rect().height() - 50.);
            ui.heading("Шлюз стенда · Симуляция");
            ui.weak("Симуляция · Только тестовые телефоны и трафик");
            ui.horizontal(|ui| {
                ui.label("Телефонов");
                egui::ComboBox::from_id_salt("size")
                    .width(58.)
                    .selected_text(self.phones.len().to_string())
                    .show_ui(ui, |ui| {
                        for size in [1, 2, 20] {
                            if ui
                                .selectable_label(self.phones.len() == size, size.to_string())
                                .clicked()
                            {
                                *self = Self::new(size);
                            }
                        }
                    });
                ui.weak(format!(
                    "Сеть · lab-wifi-isolated     Время · {} с",
                    self.now
                ));
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height((ctx.screen_rect().height() - 390.).clamp(100., 200.))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    egui::Grid::new("lab_phones")
                        .num_columns(4)
                        .min_col_width(150.)
                        .striped(true)
                        .show(ui, |ui| {
                            for h in ["Телефон", "Клиент Wi-Fi", "Интернет", "Версия"]
                            {
                                ui.strong(h);
                            }
                            ui.end_row();
                            for i in 0..self.phones.len() {
                                if ui
                                    .selectable_label(
                                        self.selected == i,
                                        format!("LAB-{:02}", i + 1),
                                    )
                                    .clicked()
                                {
                                    self.select(i);
                                }
                                let p = &self.phones[i];
                                ui.label(client_name(p.client));
                                if p.issue(self.now).is_some() {
                                    ui.label(if p.client.is_none() {
                                        "Без привязки"
                                    } else {
                                        "Не подтверждено"
                                    });
                                    ui.label("—");
                                } else {
                                    ui.label(p.label());
                                    ui.label(p.version.to_string());
                                }
                                ui.end_row();
                            }
                        });
                });
            ui.separator();
            let i = self.selected;
            ui.horizontal(|ui| {
                ui.label("Клиент Wi-Fi");
                egui::ComboBox::from_id_salt("client")
                    .selected_text(client_name(self.client))
                    .show_ui(ui, |ui| {
                        for j in 0..self.phones.len() {
                            ui.selectable_value(&mut self.client, Some(j), client_name(Some(j)));
                        }
                    });
                if ui.button("Подтвердить привязку").clicked() {
                    self.bind();
                }
                let p = &mut self.phones[i];
                if ui
                    .add_enabled(
                        p.issue(self.now).is_none(),
                        egui::Button::new("Уйти из сети"),
                    )
                    .clicked()
                {
                    p.offline = true;
                    p.version += 1;
                    self.notice = "";
                }
            });
            let p = &self.phones[i];
            let issue = p.issue(self.now);
            if let Some((meter, version, checked)) = p.last {
                ui.label(meter.summary(self.now, issue.is_none()));
                if let Some(msg) = issue {
                    ui.colored_label(
                        crate::chrome::colors().warning,
                        format!(
                            "{msg} Последнее правило · {}, v{version} · {} с назад.",
                            p.label(),
                            self.now - checked
                        ),
                    );
                }
            } else {
                ui.weak("Счётчики появятся после подтверждения привязки.");
            }
            ui.label(self.notice);
            let blocked = p.blocked;
            let version = p.version;
            ui.horizontal_wrapped(|ui| {
                for (block, label) in [(true, "Заблокировать интернет"), (false, "Вернуть доступ")]
                {
                    if ui
                        .add_enabled(
                            issue.is_none() && block != blocked,
                            egui::Button::new(label),
                        )
                        .clicked()
                    {
                        self.confirm = Some((i, version, block));
                    }
                }
                if ui.button("Тестовый трафик").clicked() {
                    self.generate();
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Пропустить 31 с").clicked() {
                    self.now += 31;
                    self.notice = "";
                }
                if ui.button("Перезапустить шлюз").clicked() {
                    self.restart();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = ui.button("Закрыть").clicked()
                });
            });
        });
        if let Some((i, _, block)) = self.confirm {
            let confirm = egui::Modal::new("lab_confirm".into()).show(ctx, |ui| {
                let op = if block {
                    "Заблокировать интернет"
                } else {
                    "Вернуть доступ"
                };
                ui.strong("Симуляция");
                ui.label(format!(
                    "{op} для LAB-{:02} · {}?",
                    i + 1,
                    client_name(self.phones[i].client)
                ));
                ui.horizontal(|ui| {
                    if ui.button("Да").clicked() {
                        self.change();
                    }
                    if ui.button("Нет").clicked() {
                        self.confirm = None;
                    }
                });
            });
            if confirm.should_close() {
                self.confirm = None;
            }
            return true;
        }
        !close && !dialog.should_close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bound(n: usize) -> Lab {
        let mut lab = Lab::new(n);
        for i in 0..n {
            lab.select(i);
            lab.client = Some(i);
            lab.bind();
        }
        lab.select(0);
        lab.generate();
        lab
    }
    #[test]
    fn rehearsal_only_changes_one_client() {
        for n in [1, 2, 20] {
            let mut l = bound(n);
            l.confirm = Some((0, 1, true));
            l.change();
            l.generate();
            assert!(l.phones[0].blocked);
            assert_eq!(l.phones[0].meter.batches, 1);
            assert!(l.phones[1..].iter().all(|p| p.meter.batches == 2));
            l.confirm = Some((0, 1, false));
            l.change();
            assert!(l.phones[0].blocked);
            l.confirm = Some((0, 2, false));
            l.change();
            l.generate();
            assert_eq!(l.phones[0].meter.batches, 2);
        }
    }
    #[test]
    fn identity_and_telemetry_expire_separately() {
        let mut l = bound(1);
        assert!(l.phones[0].meter.summary(15, true).contains("Актуальны"));
        assert!(l.phones[0].meter.summary(16, true).contains("Устарели"));
        assert!(l.phones[0].issue(30).is_none());
        l.now = 31;
        l.generate();
        assert!(l.phones[0].issue(31).is_some());
        assert_eq!(l.phones[0].meter.batches, 1);
        l.bind();
        assert_eq!(l.phones[0].version, 2);
        assert!(l.phones[0].issue(31).is_none());
        l.phones[0].offline = true;
        l.phones[0].version += 1;
        l.generate();
        assert_eq!(l.phones[0].meter.batches, 1);
        l.bind();
        assert_eq!(l.phones[0].version, 4);
    }
    #[test]
    fn restart_preserves_history_until_confirmed() {
        let mut l = bound(2);
        l.confirm = Some((0, 1, true));
        l.change();
        l.restart();
        let p = &l.phones[0];
        assert!(p.issue(0).is_some());
        assert!(p.last.unwrap().0.summary(0, false).contains("600 Б"));
        l.bind();
        let p = &l.phones[0];
        assert!(p.blocked);
        assert_eq!(p.version, 3);
        assert_eq!(p.last.unwrap().0.generation, 2);
        assert_eq!(p.last.unwrap().0.batches, 0);
    }
    #[test]
    fn client_binding_cannot_be_reassigned() {
        let mut l = Lab::new(2);
        l.client = Some(0);
        l.bind();
        l.select(1);
        l.client = Some(0);
        l.bind();
        assert_eq!(l.phones[1].client, None);
        l.select(0);
        l.client = Some(1);
        l.bind();
        assert_eq!(l.phones[0].client, Some(0));
    }
}
