use droidhub_core::pilot_usb;
use eframe::egui;
use serde_json::Value;
use std::collections::BTreeMap;

type Selection = BTreeMap<String, String>;

struct Phone {
    serial: String,
    transport: String,
    usb: String,
    label: String,
    stale: bool,
}

impl Phone {
    fn matches(&self, rows: &[Value]) -> bool {
        !self.stale
            && super::park_selection::valid(rows, &self.serial, &self.transport)
            && rows
                .iter()
                .any(|r| r["serial"] == self.serial && r["usb"] == self.usb)
    }
}

pub(super) struct Picker {
    phones: Vec<Phone>,
    draft: Selection,
    cursor: usize,
    initial: bool,
    single: bool,
}
impl Picker {
    pub(super) fn new(
        rows: &[Value],
        selected: &Selection,
        alias: impl Fn(&str) -> String,
    ) -> Self {
        let mut draft = Selection::new();
        let mut phones = Vec::new();
        let labels = phone_labels(rows, &alias);
        for row in rows {
            let (Some(serial), Some(tid), Some(usb)) = (
                row["serial"].as_str(),
                row["transport"].as_str(),
                row["usb"].as_str(),
            ) else {
                continue;
            };
            if !super::park_selection::valid(rows, serial, tid) {
                continue;
            }
            let mut label = labels[serial].clone();
            if let Some(model) = row["model"]
                .as_str()
                .filter(|m| !m.is_empty() && !label.starts_with(*m) && *m != serial)
            {
                label.push_str(" · ");
                label.push_str(model);
            }
            phones.push(Phone {
                serial: serial.into(),
                transport: tid.into(),
                usb: usb.into(),
                label,
                stale: false,
            });
            if selected.get(serial).is_some_and(|t| t == tid) {
                draft.insert(serial.to_owned(), tid.to_owned());
            }
        }
        Self {
            phones,
            draft,
            cursor: 0,
            initial: true,
            single: false,
        }
    }
    pub(super) fn single_phone(mut self, single: bool) -> Self {
        self.single = single;
        if single {
            self.cursor = self
                .phones
                .iter()
                .position(|p| self.draft.contains_key(&p.serial))
                .unwrap_or(0);
        }
        self
    }
    // A disconnected phone stays unavailable for the lifetime of this dialog,
    // even if ADB later reuses the same transport number.
    fn observe(&mut self, rows: &[Value]) {
        for phone in &mut self.phones {
            if !phone.matches(rows) {
                phone.stale = true;
            }
        }
    }
    fn valid(&self, rows: &[Value]) -> bool {
        if self.single && self.draft.len() != 1 {
            return false;
        }
        self.draft.is_empty()
            || (current(rows, &self.draft)
                && self
                    .phones
                    .iter()
                    .filter(|p| self.draft.contains_key(&p.serial))
                    .all(|p| p.matches(rows)))
    }
    fn toggle(&mut self, index: usize) {
        let p = &self.phones[index];
        if self.single && !p.stale {
            self.draft.clear();
            self.draft.insert(p.serial.clone(), p.transport.clone());
        } else if self.draft.remove(&p.serial).is_none() && !p.stale {
            self.draft.insert(p.serial.clone(), p.transport.clone());
        }
    }
    fn all(&self) -> bool {
        !self.draft.is_empty()
            && self
                .phones
                .iter()
                .all(|p| p.stale || self.draft.contains_key(&p.serial))
    }
    fn toggle_all(&mut self) {
        if self.all() {
            self.draft.clear();
        } else {
            self.draft.extend(
                self.phones
                    .iter()
                    .filter(|p| !p.stale)
                    .map(|p| (p.serial.clone(), p.transport.clone())),
            );
        }
    }
    fn list(&mut self, ui: &mut egui::Ui) -> bool {
        use egui::Key::*;
        let id = ui.make_persistent_id("diagnostic-phone-list");
        let focus = ui.interact(
            ui.available_rect_before_wrap(),
            id,
            egui::Sense::focusable_noninteractive(),
        );
        let mut reveal = self.initial;
        if self.initial {
            focus.request_focus();
        }
        let mut apply = false;
        if focus.has_focus() {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                )
            });
            let key = ui.input_mut(|input| {
                [ArrowUp, ArrowDown, Home, End, Space, Enter]
                    .into_iter()
                    .find(|k| input.consume_key(egui::Modifiers::NONE, *k))
            });
            let last = self.phones.len() - 1;
            match key {
                Some(ArrowUp) => self.cursor = self.cursor.saturating_sub(1),
                Some(ArrowDown) => self.cursor = (self.cursor + 1).min(last),
                Some(Home) => self.cursor = 0,
                Some(End) => self.cursor = last,
                Some(Space) => self.toggle(self.cursor),
                Some(Enter) => apply = true,
                _ => {}
            }
            reveal |= key.is_some();
        }
        egui::ScrollArea::vertical()
            .id_salt("diagnostic-phones")
            .max_height(280.)
            .show(ui, |ui| {
                for i in 0..self.phones.len() {
                    let phone = &self.phones[i];
                    let checked = self.draft.contains_key(&phone.serial);
                    let label = if phone.stale {
                        format!("{} · Подключение изменилось", phone.label)
                    } else {
                        if checked {
                            format!("✓  {}", phone.label)
                        } else {
                            phone.label.clone()
                        }
                    };
                    let button = egui::Button::selectable(checked, &label)
                        .truncate()
                        .sense(egui::Sense::click() - egui::Sense::focusable_noninteractive());
                    let response = ui
                        .add_sized([ui.available_width(), 26.], button)
                        .on_hover_text(format!("{label}\nСерийный номер · {}", phone.serial));
                    if focus.has_focus() && self.cursor == i {
                        ui.painter().rect_stroke(
                            response.rect,
                            3.,
                            ui.visuals().selection.stroke,
                            egui::StrokeKind::Inside,
                        );
                        if reveal {
                            response.scroll_to_me(None);
                        }
                    }
                    if response.clicked() {
                        focus.request_focus();
                        self.cursor = i;
                        self.toggle(i);
                    }
                }
            });
        apply
    }
    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        rows: &[Value],
    ) -> (bool, Option<Workspace>) {
        self.observe(rows);
        let mut apply = false;
        let mut dismiss = false;
        let modal = crate::chrome::modal("scenario-phones").show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 64.).clamp(280., 440.));
            ui.label(
                egui::RichText::new(if self.single { "Выберите один телефон" } else { "Выберите телефоны" }).font(crate::chrome::bold(ui, 17.5)),
            );
            ui.separator();
            if self.phones.is_empty() {
                ui.label("Нет доступных телефонов.");
                ui.weak("Подключите телефон кабелем, разблокируйте его и разрешите отладку по USB. Затем откройте список снова.");
            } else {
                apply = self.list(ui);
                if self.single {
                    ui.weak("Выбор действует только для этого запуска.");
                } else {
                    ui.weak(format!("Выбрано {} из {} · Пробел меняет выбор", self.draft.len(), self.phones.len()));
                }
            }
            let valid = self.valid(rows);
            if self.single && self.draft.len() > 1 {
                ui.label("Нажмите на телефон, на котором хотите запустить скрипт.");
            } else if self.draft.len() > 20 {
                ui.label("Выберите не более 20 телефонов.");
            } else if !valid && !self.draft.is_empty() {
                ui.label("Снимите отметки с недоступных телефонов или откройте список заново.");
            }
            ui.separator();
            ui.horizontal(|ui| {
                if !self.single && ui
                    .add_enabled(
                        !self.draft.is_empty() || self.phones.iter().any(|p| !p.stale),
                        egui::Button::new(if self.all() {
                            "Снять выбор"
                        } else {
                            "Выбрать все"
                        }),
                    )
                    .clicked()
                {
                    self.toggle_all();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let confirm =
                        ui.add_enabled(valid, crate::chrome::primary_if(valid, "Применить"));
                    let cancel = ui.button("Отмена");
                    dismiss = cancel.clicked();
                    if self.initial && self.phones.is_empty() {
                        if valid { confirm.request_focus(); } else { cancel.request_focus(); }
                    }
                    apply |= confirm.clicked();
                });
            });
        });
        self.initial = false;
        if dismiss || modal.should_close() {
            return (true, None);
        }
        if apply && self.valid(rows) {
            let mut workspace = Workspace::default();
            workspace.reset(rows, &self.draft);
            workspace.order = self
                .phones
                .iter()
                .filter(|p| workspace.targets.contains_key(&p.serial))
                .map(|p| p.serial.clone())
                .collect();
            (true, Some(workspace))
        } else {
            (false, None)
        }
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
    assert_eq!(picker.phones[0].label, "Мой телефон");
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
    order: Vec<String>,
    ports: BTreeMap<String, String>,
    pub targets: Selection,
    pub excluded: BTreeMap<String, &'static str>,
}
impl Workspace {
    pub fn reset(&mut self, rows: &[Value], selected: &Selection) {
        self.targets.clone_from(selected);
        self.order.clear();
        self.ports.clear();
        for row in rows {
            let (Some(serial), Some(usb)) = (row["serial"].as_str(), row["usb"].as_str()) else {
                continue;
            };
            if selected.contains_key(serial) {
                self.order.push(serial.to_owned());
                self.ports.insert(serial.to_owned(), usb.to_owned());
            }
        }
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
                    if !rows.iter().any(|r| {
                        r["serial"] == *serial
                            && r["transport"] == *tid
                            && r["usb"].as_str() == self.ports.get(serial).map(String::as_str)
                    }) =>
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

fn short_serial(serial: &str) -> String {
    serial
        .chars()
        .skip(serial.chars().count().saturating_sub(4))
        .collect()
}

fn device_label(serial: &str, name: &str) -> String {
    if name.trim().is_empty() || name == serial {
        format!("Телефон · {}", short_serial(serial))
    } else {
        name.trim().to_owned()
    }
}

// Use the whole connected list even for a single selection so that two phones
// with identical names stay distinguishable throughout the confirmation.
fn phone_labels(rows: &[Value], alias: &impl Fn(&str) -> String) -> Selection {
    let mut names = Selection::new();
    let mut counts = BTreeMap::new();
    for row in rows {
        let Some(serial) = row["serial"].as_str() else {
            continue;
        };
        let name = alias(serial);
        let name = if name.trim().is_empty() || name == serial {
            row["model"].as_str().unwrap_or_default()
        } else {
            &name
        };
        let label = device_label(serial, name);
        *counts.entry(label.clone()).or_insert(0) += 1;
        names.insert(serial.to_owned(), label);
    }
    let mut seen = std::collections::BTreeSet::new();
    for (serial, label) in &mut names {
        if counts[label] > 1 {
            let suffix = short_serial(serial);
            if !label.ends_with(&format!(" · {suffix}")) {
                label.push_str(&format!(" · {suffix}"));
            }
        }
        let base = label.clone();
        let mut number = 1;
        while !seen.insert(label.clone()) {
            number += 1;
            *label = format!("{base} ({number})");
        }
    }
    names
}

impl Workspace {
    pub(super) fn names(&self, rows: &[Value], alias: impl Fn(&str) -> String) -> Selection {
        let mut names = phone_labels(rows, &alias);
        names.retain(|serial, _| self.targets.contains_key(serial));
        names
    }

    pub fn table(
        &self,
        ui: &mut egui::Ui,
        rows: &[Value],
        alias: impl Fn(&str) -> String,
        charge: impl Fn(&str, &str) -> String,
    ) {
        let names = phone_labels(rows, &alias);
        if !self.targets.is_empty() {
            egui::ScrollArea::vertical()
                .id_salt("targets")
                .max_height(132.)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for serial in &self.order {
                        let Some(tid) = self.targets.get(serial) else {
                            continue;
                        };
                        let label = names
                            .get(serial)
                            .cloned()
                            .unwrap_or_else(|| device_label(serial, &alias(serial)));
                        let row = rows.iter().find(|r| {
                            r["serial"] == *serial
                                && r["transport"] == *tid
                                && r["status"] == "ready"
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&label)
                                .on_hover_text(format!("Серийный номер · {serial}"));
                            let Some(row) = row else {
                                ui.colored_label(
                                    crate::chrome::colors().warning,
                                    "Нет связи по USB",
                                );
                                return;
                            };
                            if let Some(model) = row["model"]
                                .as_str()
                                .filter(|m| !m.is_empty() && !label.starts_with(*m) && *m != serial)
                            {
                                ui.weak(model);
                            }
                            let battery = row["battery"]
                                .as_u64()
                                .filter(|v| *v <= 100)
                                .map(|v| format!("{v}%"))
                                .unwrap_or_else(|| charge(serial, tid));
                            if !battery.is_empty() && battery != "—" {
                                ui.weak(format!("Заряд {battery}"));
                            }
                            crate::chrome::status_pill(
                                ui,
                                "Подключён по USB",
                                crate::chrome::StatusKind::Good,
                            );
                        });
                    }
                });
        }
        if !self.excluded.is_empty() {
            ui.colored_label(
                crate::chrome::colors().warning,
                "Эти телефоны не участвуют в запуске",
            );
            egui::ScrollArea::vertical()
                .id_salt("excluded-targets")
                .max_height(90.)
                .show(ui, |ui| {
                    for (serial, reason) in &self.excluded {
                        let label = names
                            .get(serial)
                            .cloned()
                            .unwrap_or_else(|| device_label(serial, &alias(serial)));
                        // Original strings are part of the journal's allowlist.
                        let reason = match *reason {
                            "USB отключён"
                                if super::park_selection::transport(rows, serial).is_some() =>
                            {
                                "Снова на связи. Выберите телефон заново."
                            }
                            "Конфликт USB-транспорта" => {
                                "Не удалось различить телефоны. Подключите их по очереди."
                            }
                            "Пауза в опросе USB" => {
                                "Проверьте подключение после перерыва."
                            }
                            "USB отключён" => "Подключите телефон по USB.",
                            "USB-подключение изменилось" => {
                                "Выберите телефон заново после подключения."
                            }
                            other => other,
                        };
                        ui.label(format!("{label} · {reason}"))
                            .on_hover_text(format!("Серийный номер · {serial}"));
                    }
                });
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Key;
    use serde_json::json;

    fn rows() -> Vec<Value> {
        vec![
            json!({"serial":"Z","transport":"7","usb":"1","status":"ready"}),
            json!({"serial":"A","transport":"9","usb":"2","status":"ready"}),
        ]
    }

    fn draw(
        ctx: &egui::Context,
        picker: &mut Picker,
        rows: &[Value],
        key: Option<Key>,
    ) -> (bool, Option<Workspace>) {
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(840., 540.),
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
        let mut result = (false, None);
        let _ = ctx.run(input, |ctx| {
            if !result.0 {
                result = picker.show(ctx, rows);
            }
        });
        result
    }

    fn opened(rows: &[Value], selected: &Selection) -> (egui::Context, Picker) {
        let ctx = egui::Context::default();
        let mut picker = Picker::new(rows, selected, |_| String::new());
        for _ in 0..3 {
            assert!(!draw(&ctx, &mut picker, rows, None).0);
        }
        (ctx, picker)
    }

    #[test]
    fn keyboard_draft_applies_in_snapshot_order_without_changing_park() {
        let mut rows = rows();
        let selected = Selection::from([("A".into(), "9".into())]);
        let (ctx, mut picker) = opened(&rows, &selected);
        draw(&ctx, &mut picker, &rows, Some(Key::Space));
        assert_eq!(picker.draft.len(), 2);
        draw(&ctx, &mut picker, &rows, Some(Key::ArrowDown));
        assert_eq!(picker.cursor, 1);
        assert_eq!(picker.draft.len(), 2);
        rows.reverse();
        let (closed, w) = draw(&ctx, &mut picker, &rows, Some(Key::Enter));
        assert!(closed);
        let w = w.unwrap();
        assert_eq!(w.order, ["Z", "A"]);
        assert!(current(&rows, &w.targets));
        assert_eq!(selected.len(), 1);
    }

    #[test]
    fn escape_discards_changes_and_empty_apply_cannot_launch() {
        let rows = rows();
        let (ctx, mut picker) = opened(&rows, &Selection::new());
        picker.toggle_all();
        let (closed, result) = draw(&ctx, &mut picker, &rows, Some(Key::Escape));
        assert!(closed && result.is_none());
        for list in [&rows[..], &[][..]] {
            let (ctx, mut picker) = opened(list, &Selection::new());
            picker.toggle_all();
            picker.toggle_all();
            let (closed, w) = draw(&ctx, &mut picker, list, Some(Key::Enter));
            assert!(closed);
            let w = w.unwrap();
            assert!(w.targets.is_empty() && w.excluded.is_empty());
            assert!(!current(list, &w.targets));
        }
    }

    #[test]
    fn lost_device_cannot_rejoin_the_open_picker_even_when_transport_is_reused() {
        let rows = rows();
        let (ctx, mut picker) = opened(&rows, &Selection::new());
        picker.toggle_all();
        draw(&ctx, &mut picker, &rows[1..], None);
        assert!(!draw(&ctx, &mut picker, &rows, Some(Key::Enter)).0);
        assert!(picker.phones[0].stale);
        picker.toggle(0);
        picker.toggle(0);
        assert!(!picker.draft.contains_key("Z"));
        picker.toggle_all();
        assert!(picker.draft.is_empty());
        picker.toggle_all();
        assert_eq!(picker.draft, Selection::from([("A".into(), "9".into())]));
        assert!(picker.valid(&rows));
    }

    #[test]
    fn reused_transport_on_another_port_invalidates_the_picker_and_workspace() {
        let mut rows = rows();
        let selected = Selection::from([("Z".into(), "7".into())]);
        let picker = Picker::new(&rows, &selected, |_| String::new());
        let mut w = Workspace::default();
        w.reset(&rows, &selected);
        rows[0]["usb"] = json!("new-port");
        assert!(!picker.valid(&rows));
        assert!(w.recheck(&rows));
        assert!(w.targets.is_empty());
        assert_eq!(w.excluded["Z"], "USB-подключение изменилось");
        assert_eq!(device_label("Z", "Стол"), "Стол");
        assert_eq!(device_label("Z", "Z"), "Телефон · Z");
    }

    #[test]
    fn fleet_over_limit_requires_explicit_reduction() {
        let rows: Vec<_>=(1..=21).map(|id|json!({"serial":format!("D{id}"),"transport":id.to_string(),"usb":"1","status":"ready"})).collect();
        let mut picker = Picker::new(&rows, &Selection::new(), |_| String::new());
        picker.toggle_all();
        assert_eq!(picker.draft.len(), 21);
        assert!(!picker.valid(&rows));
        picker.toggle(20);
        assert!(picker.valid(&rows));
    }
}
