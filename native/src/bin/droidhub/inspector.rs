use super::{GroupCommand, Viewer, POLL_INTERVAL};
use eframe::egui;
use std::collections::BTreeMap;
type Targets = BTreeMap<String, String>;

#[derive(Default)]
pub(crate) struct Inspector {
    active: usize,
    broadcast: bool,
    text: String,
    url: String,
    power: bool,
}

fn ready(viewer: &Viewer) -> bool {
    viewer.started
        && viewer.texture.is_some()
        && viewer.guard.as_ref().is_some_and(|g| g.check().is_ok())
        && viewer.action.is_none()
}

impl Inspector {
    pub(crate) fn remove(&mut self, index: usize) {
        let active = if self.active == index {
            0
        } else {
            self.active - usize::from(index < self.active)
        };
        *self = Self {
            active,
            ..Default::default()
        };
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        slots: &mut [(Targets, Viewer)],
        alias: impl Fn(&str) -> String,
    ) -> Option<usize> {
        if slots.is_empty() {
            return None;
        }
        self.active = self.active.min(slots.len() - 1);
        for (binding, v) in slots.iter_mut() {
            v.update_frame(ui, binding);
            v.poll_command(ui);
            v.schedule();
            if v.started {
                ui.ctx().request_repaint_after(POLL_INTERVAL);
            }
        }
        let all_ready = slots.len() > 1
            && slots.iter().all(|(_, v)| {
                v.started
                    && v.texture.is_some()
                    && v.guard.as_ref().is_some_and(|g| g.check().is_ok())
            });
        if !all_ready {
            self.broadcast = false;
            self.power = false;
        }
        let names = slots
            .iter()
            .map(|(binding, _)| {
                let s = binding.first_key_value().unwrap().0;
                let name = alias(s);
                if name.is_empty() {
                    s.clone()
                } else {
                    name
                }
            })
            .collect::<Vec<_>>();
        let command = self.panel(ui, slots, &names, all_ready);
        if let Some(cmd) = command {
            self.power = false;
            for (i, (_, v)) in slots.iter_mut().enumerate() {
                if (i == self.active || self.broadcast) && ready(v) {
                    if let Some(action) = cmd.action((1, 1)) {
                        v.send(action);
                    }
                }
            }
        }
        self.frames(ui, slots, &names)
    }
    pub(crate) fn empty(ui: &mut egui::Ui) -> bool {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Экран телефона").font(super::super::chrome::bold(ui, 23.)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled(false, egui::Button::new("Закрыть экраны"));
                ui.add_enabled(false, egui::Button::new("Отдельные окна").frame(false));
            });
        });
        ui.add_space(6.);
        Self::default().panel(ui, &mut [], &[], false);
        egui::Frame::new()
            .fill(egui::Color32::from_gray(20))
            .corner_radius(10)
            .stroke(egui::Stroke::new(1_f32, egui::Color32::from_gray(45)))
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.add_space((ui.available_height() * 0.5 - 59.).max(0.));
                ui.vertical_centered(|ui| {
                    super::super::chrome::phone_icon(ui);
                    ui.add_space(10.);
                    ui.label(
                        egui::RichText::new("Нет активного экрана")
                            .font(super::super::chrome::bold(ui, 19.)),
                    );
                    ui.weak("Дважды нажмите на карточку телефона в Парке.");
                    ui.button("В Парк").clicked()
                })
                .inner
            })
            .inner
    }
    fn panel(
        &mut self,
        ui: &mut egui::Ui,
        slots: &mut [(Targets, Viewer)],
        names: &[String],
        all_ready: bool,
    ) -> Option<GroupCommand> {
        let mut command = None;
        egui::SidePanel::right("phone-actions")
            .exact_width(256.)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().window_fill())
                    .inner_margin(10),
            )
            .show_inside(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("phone-tools")
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "Активное: {}",
                                names
                                    .get(self.active)
                                    .map(String::as_str)
                                    .unwrap_or("не выбрано")
                            ))
                            .font(super::super::chrome::bold(ui, 13.))
                            .color(egui::Color32::from_rgb(86, 150, 255))
                            .background_color(egui::Color32::from_rgb(29, 44, 68)),
                        );
                        if ui
                            .add_enabled(
                                all_ready,
                                egui::Checkbox::new(&mut self.broadcast, "На все экраны"),
                            )
                            .changed()
                        {
                            self.power = false;
                        }
                        let enabled = if self.broadcast {
                            slots.iter().all(|(_, v)| ready(v))
                        } else {
                            slots.get(self.active).is_some_and(|(_, v)| ready(v))
                        };
                        ui.spacing_mut().button_padding.x = 4.;
                        ui.spacing_mut().text_edit_width = ui.available_width() - 12.;
                        ui.add_enabled_ui(enabled, |ui| {
                            ui.label(
                                egui::RichText::new("Аппаратные клавиши")
                                    .font(super::super::chrome::bold(ui, 16.)),
                            );
                            egui::Grid::new("phone-keys")
                                .num_columns(3)
                                .spacing([3., 4.])
                                .show(ui, |ui| {
                                    for (i, (label, k)) in [
                                        ("Назад", 4),
                                        ("Домой", 3),
                                        ("Недавние", 187),
                                        ("Питание", 26),
                                        ("Громк. +", 24),
                                        ("Громк. −", 25),
                                    ]
                                    .into_iter()
                                    .enumerate()
                                    {
                                        if ui
                                            .add(
                                                egui::Button::new(label)
                                                    .min_size(egui::vec2(68., 26.)),
                                            )
                                            .clicked()
                                        {
                                            if k == 26 && self.broadcast {
                                                self.power = true;
                                            } else {
                                                command = Some(GroupCommand::Key(k));
                                            }
                                        }
                                        if i % 3 == 2 {
                                            ui.end_row();
                                        }
                                    }
                                });
                            if self.power
                                && self.broadcast
                                && ui.button("Питание на всех экранах?").clicked()
                            {
                                command = Some(GroupCommand::Key(26));
                            }
                            ui.separator();
                            ui.label(
                                egui::RichText::new("Текст")
                                    .font(super::super::chrome::bold(ui, 16.)),
                            );
                            let field = ui.text_edit_singleline(&mut self.text);
                            let valid = droidhub_core::usb::valid_text(&self.text);
                            if ui
                                .add_enabled(
                                    valid,
                                    egui::Button::new("Отправить")
                                        .min_size(egui::vec2(ui.available_width(), 30.)),
                                )
                                .clicked()
                                || (valid
                                    && field.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                            {
                                command = Some(GroupCommand::Text(std::mem::take(&mut self.text)));
                            }
                            if !self.text.is_empty() && !valid {
                                ui.weak("До 512 печатных ASCII-символов без апострофа и %s.");
                            }
                            ui.separator();
                            ui.label(
                                egui::RichText::new("URL")
                                    .font(super::super::chrome::bold(ui, 16.)),
                            );
                            let field = ui.add(
                                egui::TextEdit::singleline(&mut self.url).hint_text("https://"),
                            );
                            let valid = droidhub_core::usb::checked_url(self.url.trim()).is_ok();
                            if ui
                                .add_enabled(
                                    valid,
                                    egui::Button::new("Открыть")
                                        .min_size(egui::vec2(ui.available_width(), 30.)),
                                )
                                .clicked()
                                || (valid
                                    && field.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                            {
                                command = Some(GroupCommand::Open(self.url.trim().to_owned()));
                            }
                        });
                        ui.separator();
                        ui.label(
                            egui::RichText::new("Поток").font(super::super::chrome::bold(ui, 16.)),
                        );
                        let Some((binding, v)) = slots.get_mut(self.active) else {
                            for label in ["Сохранить кадр…", "Перезапустить"]
                            {
                                ui.add_enabled(
                                    false,
                                    egui::Button::new(label)
                                        .min_size(egui::vec2(ui.available_width(), 30.)),
                                );
                            }
                            return;
                        };
                        v.controls(ui, binding);
                        ui.checkbox(&mut v.taps, "Нажатия и свайпы на этом экране");
                        if v.texture.is_some() {
                            v.save_controls(ui);
                        }
                    });
            });
        command
    }
    fn frames(
        &mut self,
        ui: &mut egui::Ui,
        slots: &mut [(Targets, Viewer)],
        names: &[String],
    ) -> Option<usize> {
        let mut closed = None;
        egui::Frame::new()
            .fill(egui::Color32::from_gray(20))
            .inner_margin(10)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.columns(slots.len(), |cols| {
                    for (i, (col, (binding, v))) in cols.iter_mut().zip(slots).enumerate() {
                        col.push_id(binding.first_key_value().unwrap().0, |ui| {
                            ui.set_clip_rect(ui.clip_rect().intersect(ui.max_rect()));
                            let selected = ui
                                .horizontal(|ui| {
                                    if ui
                                        .small_button("×")
                                        .on_hover_text("Закрыть экран")
                                        .clicked()
                                    {
                                        closed = Some(i);
                                    }
                                    ui.add(
                                        egui::Button::selectable(self.active == i, &names[i])
                                            .truncate(),
                                    )
                                    .clicked()
                                })
                                .inner;
                            if closed.is_none()
                                && (selected
                                    || ui.rect_contains_pointer(ui.max_rect())
                                        && ui.input(|i| i.pointer.primary_pressed()))
                            {
                                self.active = i;
                                self.power = false;
                            }
                            if !v.notice.is_empty() {
                                ui.small(&v.notice);
                            }
                            v.preview(ui, binding);
                        });
                    }
                });
            });
        closed
    }
}

#[test]
fn closing_one_slot_preserves_active_identity_and_disarms_broadcast() {
    let mut controls = Inspector {
        active: 2,
        broadcast: true,
        power: true,
        text: "draft".into(),
        ..Default::default()
    };
    controls.remove(0);
    assert_eq!(controls.active, 1);
    assert!(!controls.broadcast && !controls.power && controls.text.is_empty());
    controls.remove(1);
    assert_eq!(controls.active, 0);
}

#[test]
fn empty_inspector_cannot_dispatch_or_broadcast() {
    let ctx = egui::Context::default();
    let mut inspector = Inspector::default();
    let _ = ctx.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            assert!(inspector.panel(ui, &mut [], &[], false).is_none());
        });
    });
    assert!(!inspector.broadcast && !inspector.power);
    assert!(inspector.text.is_empty() && inspector.url.is_empty());
}
