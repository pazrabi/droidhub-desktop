use droidhub_core::pilot_usb;
use eframe::egui;
use serde_json::Value;
use std::collections::BTreeMap;

type Selection = BTreeMap<String, String>;
pub(super) struct Picker {
    phones: Vec<(String, String, String)>,
    draft: Selection,
}
impl Picker {
    pub(super) fn new(
        rows: &[Value],
        selected: &Selection,
        alias: impl Fn(&str) -> String,
    ) -> Self {
        let mut draft = Selection::new();
        let mut phones = Vec::new();
        for row in rows {
            let Some(serial) = row["serial"].as_str() else {
                continue;
            };
            if pilot_usb::presence(rows, serial) != Some(true) {
                continue;
            }
            let tid = row["transport"].as_str().unwrap();
            if rows.iter().filter(|r| r["transport"] == tid).count() != 1 {
                continue;
            }
            let name = alias(serial);
            let name = if name.is_empty() {
                row["model"].as_str().unwrap_or("")
            } else {
                &name
            };
            let label = if name.is_empty() || name == serial {
                serial.into()
            } else {
                format!("{name} · {serial}")
            };
            phones.push((serial.to_owned(), tid.to_owned(), label));
            if selected.get(serial).is_some_and(|t| t == tid) {
                draft.insert(serial.to_owned(), tid.to_owned());
            }
        }
        Self { phones, draft }
    }
    fn valid(&self, rows: &[Value]) -> bool {
        current(rows, &self.draft)
    }
    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        rows: &[Value],
    ) -> (bool, Option<Selection>) {
        let mut apply = false;
        let mut dismiss = false;
        let modal = egui::Modal::new("scenario-phones".into()).show(ctx, |ui| {
            ui.set_width(410.);
            ui.heading("Телефоны для диагностики");
            ui.separator();
            if self.phones.is_empty() {
                ui.label("Нет доступных телефонов для диагностики.");
                ui.weak("Подключите устройства по USB и авторизуйте ADB-доступ.");
            } else {
                egui::ScrollArea::vertical()
                    .max_height(280.)
                    .show(ui, |ui| {
                        for (serial, tid, label) in &self.phones {
                            let mut checked = self.draft.contains_key(serial);
                            if ui.checkbox(&mut checked, label).changed() {
                                if checked {
                                    self.draft.insert(serial.clone(), tid.clone());
                                } else {
                                    self.draft.remove(serial);
                                }
                            }
                        }
                    });
            }
            let valid = self.valid(rows);
            if self.draft.len() > 20 {
                ui.label("Выберите не более 20 телефонов.");
            } else if !valid && !self.draft.is_empty() {
                ui.label("Подключение изменилось. Откройте список заново.");
            }
            ui.separator();
            ui.horizontal(|ui| {
                let all = self.phones.len() == self.draft.len();
                if ui
                    .add_enabled(
                        !self.phones.is_empty(),
                        egui::Button::new(if all {
                            "Снять выбор"
                        } else {
                            "Выбрать все"
                        }),
                    )
                    .clicked()
                {
                    self.draft.clear();
                    if !all {
                        self.draft
                            .extend(self.phones.iter().map(|(s, t, _)| (s.clone(), t.clone())));
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    apply = ui
                        .add_enabled(valid, egui::Button::new("Применить"))
                        .clicked();
                    dismiss = ui.button("Отмена").clicked();
                });
            });
        });
        if dismiss || modal.should_close() {
            return (true, None);
        }
        (
            apply,
            (apply && self.valid(rows)).then(|| self.draft.clone()),
        )
    }
}

#[test]
fn rejects_stale_selection_and_ambiguous_usb() {
    use serde_json::json;
    let a = json!({"serial":"A","transport":"7","usb":"1","status":"ready"});
    let b = json!({"serial":"B","transport":"7","usb":"2","status":"ready"});
    let rows = vec![a.clone()];
    let current = Selection::from([("A".into(), "7".into())]);
    let picker = Picker::new(&rows, &current, |_| "Мой телефон".into());
    assert_eq!(picker.phones[0].2, "Мой телефон · A");
    assert!(picker.valid(&rows));
    for changed in [
        vec![],
        vec![a.clone(), a.clone()],
        vec![a.clone(), b],
        vec![json!({"serial":"A","transport":"9","usb":"1","status":"ready"})],
    ] {
        assert!(!picker.valid(&changed));
        assert!(Picker::new(&changed, &current, |_| String::new())
            .draft
            .is_empty());
    }
}

pub(super) fn current(rows: &[Value], targets: &Selection) -> bool {
    let serials = targets.keys().cloned().collect::<Vec<_>>();
    pilot_usb::targets(rows, &serials).as_ref() == Ok(targets)
        && targets
            .values()
            .all(|tid| rows.iter().filter(|r| r["transport"] == *tid).count() == 1)
}

#[derive(Default)]
pub(super) struct Workspace {
    pub targets: Selection,
    pub excluded: BTreeMap<String, &'static str>,
}
impl Workspace {
    pub fn reset(&mut self, rows: &[Value], selected: &Selection) {
        self.targets.clone_from(selected);
        self.excluded.clear();
        self.recheck(rows);
    }
    pub fn suspend(&mut self) {
        for (serial, _) in std::mem::take(&mut self.targets) {
            self.excluded.insert(serial, "Пауза в опросе USB");
        }
    }
    pub fn recheck(&mut self, rows: &[Value]) -> bool {
        let before = self.targets.len();
        self.targets.retain(|serial, tid| {
            let reason = match pilot_usb::presence(rows, serial) {
                Some(false) => "USB отключён",
                None => "Телефон не готов или серийный номер неоднозначен",
                Some(true)
                    if !rows
                        .iter()
                        .any(|r| r["serial"] == *serial && r["transport"] == *tid) =>
                {
                    "USB-подключение изменилось"
                }
                Some(true) if rows.iter().filter(|r| r["transport"] == *tid).count() != 1 => {
                    "Конфликт USB-транспорта"
                }
                Some(true) => return true,
            };
            self.excluded.insert(serial.clone(), reason);
            false
        });
        before != self.targets.len()
    }
}

impl Workspace {
    pub fn table(
        &self,
        ui: &mut egui::Ui,
        rows: &[Value],
        alias: impl Fn(&str) -> String,
        charge: impl Fn(&str, &str) -> String,
    ) {
        if !self.excluded.is_empty() {
            ui.strong(format!(
                "Пойдут: {}   Исключены: {}",
                self.targets.len(),
                self.excluded.len()
            ));
            ui.label("Исключённые устройства (не войдут в запуск)");
            egui::ScrollArea::vertical()
                .id_salt("excluded-targets")
                .max_height(88.)
                .show(ui, |ui| {
                    for (serial, reason) in &self.excluded {
                        ui.label(format!("{serial} · {reason}"));
                    }
                });
        }
        if self.targets.is_empty() {
            if self.excluded.is_empty() {
                ui.weak(
                    "В «Парке» не выбрано ни одного телефона. Выберите устройства для запуска.",
                );
            } else {
                ui.weak("Выберите телефоны заново.");
            }
            return;
        }
        let width = (ui.available_width() - 26.).max(500.);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(width);
            let line = |ui: &mut egui::Ui, fields: [String; 4], header: bool| {
                ui.horizontal(|ui| {
                    for (field, fraction) in fields.into_iter().zip([0.34, 0.22, 0.12, 0.32]) {
                        let text = egui::RichText::new(&field);
                        let text = if header { text.strong() } else { text };
                        ui.add_sized(
                            [width * fraction - 6., 22.],
                            egui::Label::new(text).truncate().halign(egui::Align::Min),
                        )
                        .on_hover_text(field);
                    }
                });
            };
            line(
                ui,
                ["Устройство / ID", "Модель", "Заряд", "Связь и готовность"].map(String::from),
                true,
            );
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt("targets")
                .min_scrolled_height(72.)
                .max_height(84.)
                .show(ui, |ui| {
                    ui.set_min_height(70.);
                    for (serial, tid) in &self.targets {
                        let name = alias(serial);
                        let label = if name.is_empty() {
                            serial.clone()
                        } else {
                            format!("{name} · {serial}")
                        };
                        let row = rows.iter().find(|r| {
                            r["serial"] == *serial
                                && r["transport"] == *tid
                                && r["status"] == "ready"
                        });
                        let model = row.and_then(|r| r["model"].as_str()).unwrap_or("—");
                        let battery = row
                            .and_then(|r| r["battery"].as_u64())
                            .filter(|v| *v <= 100)
                            .map(|v| format!("{v}%"))
                            .unwrap_or_else(|| charge(serial, tid));
                        let status = if row.is_none() {
                            "USB недоступен"
                        } else {
                            "USB · Готов"
                        };
                        line(ui, [label, model.into(), battery, status.into()], false);
                    }
                });
        });
    }
}

#[test]
fn exclusions_preserve_remaining_targets_and_never_automatically_rejoin() {
    use serde_json::json;
    let rows = [
        json!({"serial":"A","transport":"7","usb":"1","status":"ready"}),
        json!({"serial":"B","transport":"8","usb":"2","status":"ready"}),
    ];
    let mut w = Workspace::default();
    let selected = Selection::from([("A".into(), "7".into()), ("B".into(), "8".into())]);
    w.reset(&rows, &selected);
    assert!(w.recheck(&rows[1..]));
    assert_eq!(w.excluded["A"], "USB отключён");
    assert!(!w.recheck(&rows));
    assert_eq!(w.targets.len(), 1);
    assert_eq!(w.targets["B"], "8");
    w.suspend();
    assert!(!w.recheck(&rows));
    assert!(w.targets.is_empty());
    assert_eq!(w.excluded.len(), 2);
    w.reset(&rows, &selected);
    assert_eq!(w.targets, selected);
    assert!(w.excluded.is_empty());
}
