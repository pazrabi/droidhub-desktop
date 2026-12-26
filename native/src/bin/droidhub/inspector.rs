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
    restart: bool,
}

fn slot_title(name: &str, serial: &str) -> String {
    if name == serial {
        return name.into();
    }
    let offset = serial.char_indices().rev().nth(3).map_or(0, |(at, _)| at);
    format!("{name} ({})", &serial[offset..])
}

#[test]
fn similar_phone_names_use_only_the_serial_suffix() {
    assert_eq!(slot_title("Pixel", "ABCDE1234"), "Pixel (1234)");
    assert_eq!(slot_title("Pixel", "ABC"), "Pixel (ABC)");
    assert_eq!(slot_title("ABC", "ABC"), "ABC");
}

fn ready(viewer: &Viewer) -> bool {
    viewer.started
        && viewer.texture.is_some()
        && viewer.guard.as_ref().is_some_and(|g| g.check().is_ok())
        && viewer.action.is_none()
}

fn fallback_to_frames(v: &mut Viewer) {
    // Only decoder failures permit a fallback. USB identity errors must stop capture.
    if v.live && !v.started && matches!(v.error, Some("FFMPEG_MISSING" | "VIDEO_FAILED")) {
        v.live = false;
        v.start();
        v.notice = "Видео недоступно. Показываем отдельные кадры.".into();
    }
}

impl Inspector {
    pub(crate) fn take_restart(&mut self) -> bool {
        std::mem::take(&mut self.restart)
    }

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
        names: &[String],
    ) -> Option<usize> {
        if slots.is_empty() {
            return None;
        }
        self.active = self.active.min(slots.len() - 1);
        for (index, (binding, v)) in slots.iter_mut().enumerate() {
            if index != self.active {
                v.canvas_focus = None;
                v.keyboard.clear();
            }
            v.update_frame(ui, binding);
            fallback_to_frames(v);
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
        let command = self.panel(ui, slots, names, all_ready);
        if self.restart {
            return None;
        }
        if let Some(cmd) = command {
            self.power = false;
            for (i, (_, v)) in slots.iter_mut().enumerate() {
                if (i == self.active || self.broadcast) && ready(v) {
                    if let GroupCommand::Text(text) = &cmd {
                        v.send(super::Manual::Text(text.clone()));
                    } else if let Some(action) = cmd.action((1, 1)) {
                        v.send(action);
                    }
                }
            }
        }
        self.frames(ui, slots, names)
    }
    pub(crate) fn empty(ui: &mut egui::Ui) -> bool {
        super::super::chrome::toolbar(ui, |ui| {
            ui.label(egui::RichText::new("Экраны").font(super::super::chrome::bold(ui, 19.)));
        });
        ui.add_space(8.);
        super::super::chrome::surface()
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.add_space((ui.available_height() * 0.45 - 64.).max(0.));
                ui.vertical_centered(|ui| {
                    super::super::chrome::phone_icon(ui);
                    ui.add_space(12.);
                    ui.label(
                        egui::RichText::new("Нет подключённых телефонов")
                            .font(super::super::chrome::bold(ui, 17.)),
                    );
                    ui.add_space(4.);
                    ui.weak("Подключите телефон кабелем USB. Он появится здесь автоматически.");
                    ui.add_space(12.);
                    ui.add(
                        super::super::chrome::primary("К телефонам")
                            .min_size(egui::vec2(204., 32.)),
                    )
                    .clicked()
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
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(crate::chrome::colors().surface)
                    .stroke(egui::Stroke::new(1_f32, crate::chrome::colors().line))
                    .corner_radius(10)
                    .inner_margin(12),
            )
            .show_inside(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("phone-tools")
                    .show(ui, |ui| {
                        crate::chrome::pill(
                            ui,
                            &format!(
                                "Активное: {}",
                                names
                                    .get(self.active)
                                    .map(String::as_str)
                                    .unwrap_or("не выбрано")
                            ),
                            crate::chrome::colors().accent,
                            crate::chrome::colors().selected,
                            crate::chrome::colors().line,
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
                                .spacing([5., 5.])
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
                                                    .min_size(egui::vec2(73., 30.)),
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
                            let valid = !self.text.is_empty() && slots.get(self.active).is_some_and(|(_,v)|v.accepts(&self.text))
                                && (!self.broadcast || slots.iter().all(|(_,v)|v.accepts(&self.text)));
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
                                ui.weak(if self.text.len()>super::MAX_PASTE {"Текст слишком длинный для scrcpy."}else{"Без scrcpy доступно до 512 печатных ASCII-символов без апострофа и %s."});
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
                        let idle = slots.iter().all(|(_, v)| v.action.is_none());
                        let Some((_, v)) = slots.get_mut(self.active) else {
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
                        if v.control().is_some(){ui.small("scrcpy · клавиатура и прокрутка").on_hover_text("Нажмите на экран телефона для ввода. Shift со стрелками выделяет текст. Escape снимает фокус.");}
                        ui.add_enabled_ui(v.texture.is_some(), |ui| v.save_controls(ui));
                        if ui
                            .add_enabled(
                                idle,
                                egui::Button::new("Перезапустить")
                                    .min_size(egui::vec2(ui.available_width(), 30.)),
                            )
                            .on_hover_text("Заново открыть все встроенные экраны в режиме видео")
                            .clicked()
                        {
                            self.restart = true;
                        }
                        ui.horizontal(|ui| {
                            if v.started {
                                if ui.add(crate::chrome::destructive("Остановить")).clicked() {
                                    v.stop();
                                }
                            } else if ui.add(crate::chrome::primary("Запустить")).clicked() {
                                v.start();
                            }
                            ui.add_enabled_ui(!v.started, |ui| {
                                ui.selectable_value(&mut v.live, false, "Кадры");
                                ui.selectable_value(&mut v.live, true, "Видео");
                            });
                        });
                        let label = if v.control().is_some() {"Нажатия, свайпы и клавиатура"} else {"Нажатия и свайпы на этом экране"};
                        if ui
                            .add_enabled(
                                v.texture.is_some(),
                                egui::Checkbox::new(&mut v.taps, label),
                            )
                            .on_hover_text("Правый щелчок — Назад. После щелчка по экрану ⌘V или Ctrl+V вставляет текст только на этот телефон.")
                            .changed()
                        {
                            v.default_taps = v.taps;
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
            .fill(crate::chrome::colors().inset)
            .inner_margin(10)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                let multi = slots.len() > 1;
                ui.columns(slots.len(), |cols| {
                    for (i, (col, (binding, v))) in cols.iter_mut().zip(slots).enumerate() {
                        let serial = binding.first_key_value().unwrap().0;
                        col.push_id(serial, |ui| {
                            ui.set_clip_rect(ui.clip_rect().intersect(ui.max_rect()));
                            let selected = ui
                                .allocate_ui_with_layout(
                                    egui::vec2(ui.available_width(), 32.),
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if multi
                                            && ui
                                                .small_button("×")
                                                .on_hover_text("Закрыть экран")
                                                .clicked()
                                        {
                                            closed = Some(i);
                                        }
                                        if ui.available_width() > 145. {
                                            ui.small(if !v.started {
                                                "Остановлено".into()
                                            } else if v.texture.is_none() {
                                                "Запуск...".into()
                                            } else if !v.live {
                                                "Кадры".into()
                                            } else if v.fps == 0 {
                                                "Видео".into()
                                            } else {
                                                format!("{} FPS", v.fps)
                                            });
                                        }
                                        ui.with_layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Button::selectable(
                                                        self.active == i,
                                                        slot_title(&names[i], serial),
                                                    )
                                                    .truncate(),
                                                )
                                                .clicked()
                                            },
                                        )
                                        .inner
                                    },
                                )
                                .inner;
                            if closed.is_none()
                                && (selected
                                    || ui.rect_contains_pointer(ui.max_rect())
                                        && ui.input(|i| i.pointer.primary_pressed()))
                            {
                                self.active = i;
                                self.power = false;
                            }
                            ui.allocate_ui_with_layout(
                                egui::vec2(ui.available_width(), 16.),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    if !v.notice.is_empty() {
                                        ui.small(&v.notice);
                                    }
                                },
                            );
                            v.preview(ui, binding, self.active == i);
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

#[test]
fn embedded_video_falls_back_only_for_decoder_failures() {
    for code in [
        "FFMPEG_MISSING",
        "VIDEO_FAILED",
        "TRANSPORT_CHANGED",
        "SESSION_CHANGED",
    ] {
        let mut v = Viewer::opened();
        assert!(v.live && v.started && v.request_tx.is_none());
        v.stop();
        v.error = Some(code);
        fallback_to_frames(&mut v);
        if matches!(code, "FFMPEG_MISSING" | "VIDEO_FAILED") {
            assert!(v.started && !v.live && v.request_tx.is_some());
            assert!(!v.notice.is_empty());
            v.stop();
            fallback_to_frames(&mut v);
            assert!(!v.started);
        } else {
            assert!(!v.started && v.request_tx.is_none());
            assert_eq!(v.error, Some(code));
        }
    }
}
