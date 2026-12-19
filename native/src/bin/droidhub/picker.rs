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
        }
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
        if self.draft.remove(&p.serial).is_none() && !p.stale {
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
                        phone.label.clone()
                    };
                    let button = egui::Button::selectable(checked, &label)
                        .truncate()
                        .sense(egui::Sense::click() - egui::Sense::focusable_noninteractive());
                    let response = ui
                        .add_sized([ui.available_width(), 26.], button)
                        .on_hover_text(label);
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
            ui.set_width(420.);
            ui.label(
                egui::RichText::new("Телефоны для сценария").font(crate::chrome::bold(ui, 17.5)),
            );
            ui.separator();
            if self.phones.is_empty() {
                ui.label("Нет доступных телефонов для диагностики.");
                ui.weak("Подключите устройства по USB и авторизуйте ADB-доступ.");
            } else {
                apply = self.list(ui);
                ui.weak(format!(
                    "Выбрано {} из {} · Пробел — изменить выбор",
                    self.draft.len(),
                    self.phones.len()
                ));
            }
            let valid = self.valid(rows);
            if self.draft.len() > 20 {
                ui.label("Выберите не более 20 телефонов.");
            } else if !valid {
                ui.label("Снимите отметки с недоступных телефонов или откройте список заново.");
            }
            ui.separator();
            ui.horizontal(|ui| {
                if ui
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
                    dismiss = ui.button("Отмена").clicked();
                    if self.initial && self.phones.is_empty() {
                        confirm.request_focus();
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
    assert_eq!(picker.phones[0].label, "Мой телефон · A");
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

fn device_label(serial: &str, name: &str) -> String {
    if name.is_empty() || name == serial {
        serial.to_owned()
    } else {
        format!("{name} ({serial})")
    }
}

fn line<const N: usize>(
    ui: &mut egui::Ui,
    width: f32,
    fields: [String; N],
    fractions: [f32; N],
    header: bool,
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 32.), egui::Sense::hover());
    if header {
        ui.painter()
            .rect_filled(rect, 6., crate::chrome::colors().control);
        ui.painter().hline(
            rect.x_range(),
            rect.bottom(),
            egui::Stroke::new(1_f32, crate::chrome::colors().line),
        );
    } else {
        ui.painter().hline(
            rect.x_range(),
            rect.bottom(),
            egui::Stroke::new(1_f32, crate::chrome::colors().line.gamma_multiply(0.5)),
        );
    }
    let mut x = rect.left();
    for (i, (field, fraction)) in fields.into_iter().zip(fractions).enumerate() {
        let w = width * fraction;
        let cell =
            egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(w, rect.height()));
        let font = if header {
            crate::chrome::bold(ui, 12.5)
        } else if i == 0 || i == 2 {
            egui::FontId::monospace(12.5)
        } else {
            egui::FontId::proportional(13.5)
        };
        let color = if header || i == 2 {
            crate::chrome::colors().muted
        } else {
            ui.visuals().text_color()
        };
        let mut job = egui::text::LayoutJob::simple_singleline(field, font, color);
        job.wrap = egui::text::TextWrapping::truncate_at_width((w - 14.).max(1.));
        let galley = ui.painter().layout_job(job);
        ui.painter()
            .with_clip_rect(cell.intersect(ui.clip_rect()))
            .galley(
                egui::pos2(cell.left() + 8., cell.center().y - galley.size().y * 0.5),
                galley,
                color,
            );
        x += w;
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
        let width = ui.available_width().max(1.);
        if !self.targets.is_empty() {
            const COLUMNS: [f32; 4] = [0.34, 0.24, 0.14, 0.28];
            line(
                ui,
                width,
                ["Устройство / ID", "Модель", "Заряд", "Состояние"].map(String::from),
                COLUMNS,
                true,
            );
            egui::ScrollArea::vertical()
                .id_salt("targets")
                .max_height(132.)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for serial in &self.order {
                        let Some(tid) = self.targets.get(serial) else {
                            continue;
                        };
                        let label = device_label(serial, &alias(serial));
                        let row = rows.iter().find(|r| {
                            r["serial"] == *serial
                                && r["transport"] == *tid
                                && r["status"] == "ready"
                        });
                        let model = row
                            .and_then(|r| r["model"].as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("—");
                        let battery = row
                            .and_then(|r| r["battery"].as_u64())
                            .filter(|v| *v <= 100)
                            .map(|v| format!("{v}%"))
                            .unwrap_or_else(|| charge(serial, tid));
                        let status = if row.is_none() {
                            "USB недоступен"
                        } else {
                            "● Готов · USB"
                        };
                        line(
                            ui,
                            width,
                            [label, model.into(), battery, status.into()],
                            COLUMNS,
                            false,
                        );
                    }
                });
        }
        if !self.excluded.is_empty() {
            ui.strong(format!(
                "Пойдут: {}   Исключены: {}",
                self.targets.len(),
                self.excluded.len()
            ));
            ui.label("Исключённые устройства (не войдут в запуск)");
            const COLUMNS: [f32; 2] = [0.4, 0.6];
            egui::Frame::group(ui.style()).show(ui, |ui| {
                line(
                    ui,
                    width,
                    ["Устройство / ID", "Причина исключения"].map(String::from),
                    COLUMNS,
                    true,
                );
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("excluded-targets")
                    .max_height(56.)
                    .show(ui, |ui| {
                        for (serial, reason) in &self.excluded {
                            line(
                                ui,
                                width,
                                [device_label(serial, &alias(serial)), (*reason).into()],
                                COLUMNS,
                                false,
                            );
                        }
                    });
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
        assert_eq!(device_label("Z", "Стол"), "Стол (Z)");
        assert_eq!(device_label("Z", "Z"), "Z");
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
