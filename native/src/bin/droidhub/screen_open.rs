use super::{
    park_selection::{valid, Marks},
    viewer::Viewer,
    Park,
};
use eframe::egui;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

type Targets = BTreeMap<String, String>;
#[derive(Default)]
pub(super) struct Opening {
    inspector: super::viewer::Inspector,
    external: Vec<(String, String)>,
    restoring: bool,
    handoff: Option<Instant>,
    pending: Option<Vec<(String, String)>>,
    notice: Option<(String, Instant)>,
    slots: Vec<(Targets, Viewer)>,
}

fn plan(
    visible: &[&Value],
    selected: &Targets,
    marks: &Marks,
    alias: impl Fn(&str) -> String,
) -> (Vec<(String, String)>, String) {
    let mut remaining = marks.all(selected);
    let mut targets = Vec::new();
    let mut excluded = Vec::new();
    for row in visible {
        let Some(s) = row["serial"].as_str() else {
            continue;
        };
        if !remaining.remove(s) {
            continue;
        }
        if let Some(t) = selected
            .get(s)
            .filter(|t| row["status"] == "ready" && row["transport"] == t.as_str())
        {
            targets.push((s.to_owned(), t.clone()));
        } else {
            excluded.push((
                s.to_owned(),
                match row["status"].as_str() {
                    Some("unauthorized") => "подтвердите отладку USB",
                    Some("offline" | "disconnected") | None => "нет связи по USB",
                    Some("hub_only") => "доступен только через Hub",
                    _ => "USB не готов",
                },
            ));
        }
    }
    excluded.extend(remaining.into_iter().map(|s| (s, "скрыт фильтром")));
    let n = excluded.len();
    let mut message = String::new();
    if n > 0 {
        let examples = excluded
            .iter()
            .take(2)
            .map(|(s, why)| {
                let name = alias(s);
                format!("{} ({why})", if name.is_empty() { s } else { &name })
            })
            .collect::<Vec<_>>()
            .join(", ");
        message = format!("Пропущено {n}: {examples}");
        if n > 2 {
            message.push_str(&format!(" и ещё {}", n - 2));
        }
    }
    (targets, message)
}

fn inspector_title(names: &[String]) -> String {
    match names {
        [] => "Экран телефона".into(),
        [one] => format!("Управление: {one}"),
        _ => format!("Управление ({}): {}", names.len(), names.join(" | ")),
    }
}

impl Opening {
    fn restart_slots(&mut self) {
        let targets = self.slots.iter().flat_map(|(t, _)| t.clone()).collect();
        self.embed(targets);
    }

    fn prune_slots(&mut self, rows: &[Value]) {
        for i in (0..self.slots.len()).rev() {
            if !self.slots[i].0.iter().all(|(s, t)| valid(rows, s, t)) {
                self.slots.remove(i);
                self.inspector.remove(i);
            }
        }
    }

    fn notify(&mut self, text: String) {
        self.notice = (!text.is_empty()).then(|| (text, Instant::now()));
    }
    pub(super) fn request(
        &mut self,
        visible: &[&Value],
        selected: &Targets,
        marks: &Marks,
        alias: impl Fn(&str) -> String,
    ) -> bool {
        let (targets, message) = plan(visible, selected, marks, alias);
        self.notify(message);
        self.pending = None;
        self.leave();
        if targets.len() > 3 {
            self.pending = Some(targets);
            return false;
        }
        if targets.is_empty() {
            return false;
        }
        self.embed(targets);
        true
    }
    pub(super) fn embed(&mut self, targets: Vec<(String, String)>) {
        self.leave();
        self.handoff = Some(Instant::now());
        self.slots = targets
            .into_iter()
            .map(|pair| (Targets::from([pair]), Viewer::opened()))
            .collect();
    }
    pub(super) fn count(&self) -> usize {
        self.slots.iter().filter(|(_, v)| v.running()).count()
    }
    pub(super) fn external_window(&mut self, serial: &str, tid: &str) {
        self.leave();
        self.external.push((serial.into(), tid.into()));
    }
    pub(super) fn away(&mut self) {
        // External windows survive navigation. Never resume a pending capture implicitly.
        self.restoring = false;
        self.handoff = None;
        self.inspector = Default::default();
        self.slots.clear();
    }
    pub(super) fn leave(&mut self) {
        self.away();
        self.external.clear();
    }
    pub(super) fn notice(&mut self, ui: &mut egui::Ui) {
        if let Some((text, at)) = &self.notice {
            if let Some(left) = Duration::from_secs(12).checked_sub(at.elapsed()) {
                ui.colored_label(crate::chrome::colors().warning, text);
                ui.ctx().request_repaint_after(left);
            } else {
                self.notice = None;
            }
        }
    }
    pub(super) fn has_slots(&self) -> bool {
        !self.slots.is_empty()
    }
}
pub(super) fn open_label(count: usize) -> String {
    if count == 0 {
        return "Открыть экраны".into();
    }
    let noun = match (count % 100, count % 10) {
        (11..=14, _) => "экранов",
        (_, 1) => "экран",
        (_, 2..=4) => "экрана",
        _ => "экранов",
    };
    format!("Открыть {count} {noun}")
}

impl Park {
    pub(super) fn choose_screens(&mut self, ui: &mut egui::Ui, allowed: bool) {
        if self.error.is_some() {
            ui.heading("Экраны");
            ui.label("Не удалось получить список телефонов через ADB.");
            if ui.button("Открыть диагностику").clicked() {
                self.page = 6;
            }
            return;
        }
        if self.rows.is_empty() {
            if self.updated.is_none() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Ищем телефоны…");
                });
            } else if super::viewer::Inspector::empty(ui) {
                self.page = 0;
            }
            return;
        }
        let fresh = allowed
            && self
                .updated
                .is_some_and(|at| at.elapsed() < Duration::from_secs(5));
        let names = self.organizer.as_ref().unwrap().phone_names(&self.rows);
        let mut pick = None;
        let rows: Vec<_> = self.rows.iter().collect();
        let keys = super::park_table::row_keys(ui, &rows);
        let ready_targets: Vec<(String, String)> = rows
            .iter()
            .filter_map(|row| {
                let serial = row["serial"].as_str()?;
                let tid = row["transport"].as_str().unwrap_or_default();
                (valid(&self.rows, serial, tid) && !self.screens.active(serial, tid))
                    .then(|| (serial.to_owned(), tid.to_owned()))
            })
            .collect();
        super::chrome::toolbar(ui, |ui| {
            ui.label(egui::RichText::new("Экраны").font(super::chrome::bold(ui, 19.)));
            super::chrome::trailing(ui, |ui| {
                if (2..=3).contains(&ready_targets.len()) {
                    let label = if ready_targets.len() == 2 && rows.len() == 2 {
                        "Открыть оба экрана".to_string()
                    } else {
                        open_label(ready_targets.len())
                    };
                    if ui
                        .add_enabled(fresh, crate::chrome::primary_if(fresh, label))
                        .clicked()
                    {
                        pick = Some(ready_targets.clone());
                    }
                }
                if !self.selected.is_empty()
                    && fresh
                    && ui.button("Групповое управление…").clicked()
                {
                    self.advanced_screens = true;
                }
                if ui.button("К телефонам").clicked() {
                    self.page = 0;
                }
            });
        });
        ui.add_space(4.);
        ui.weak(
            "Выберите телефон, чтобы открыть его живой экран и управлять им с клавиатуры и мыши.",
        );
        ui.add_space(10.);
        egui::ScrollArea::vertical()
            .id_salt("screen-picker")
            .show(ui, |ui| {
                let list_w = ui.available_width().min(920.);
                ui.set_width(list_w);
                super::chrome::surface().inner_margin(10).show(ui, |ui| {
                    ui.set_width((list_w - 22.).max(320.));
                    for (idx, (row, key)) in rows.iter().zip(&keys).enumerate() {
                        if idx != 0 {
                            ui.separator();
                        }
                        let Some(serial) = row["serial"].as_str() else {
                            continue;
                        };
                        let tid = row["transport"].as_str().unwrap_or_default();
                        let model = row["model"].as_str().unwrap_or("Телефон");
                        let ready =
                            valid(&self.rows, serial, tid) && !self.screens.active(serial, tid);
                        let name = names.get(serial).map(String::as_str).unwrap_or(serial);
                        ui.push_id(("pick-screen", key), |ui| {
                            ui.horizontal(|ui| {
                                ui.set_min_height(50.);
                                ui.spacing_mut().item_spacing.x = 10.;
                                super::chrome::phone_icon(ui);
                                ui.vertical(|ui| {
                                    ui.set_max_width((list_w - 280.).max(160.));
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(name)
                                                .font(super::chrome::bold(ui, 14.5)),
                                        )
                                        .truncate()
                                        .selectable(false),
                                    )
                                    .on_hover_text(serial);
                                    let sub = if model != name {
                                        format!("{model} · {serial}")
                                    } else {
                                        serial.to_owned()
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(sub).size(11.5).weak(),
                                        )
                                        .truncate()
                                        .selectable(false),
                                    );
                                });
                                super::chrome::trailing(ui, |ui| {
                                    if ready {
                                        if ui
                                            .add_enabled(
                                                fresh,
                                                crate::chrome::primary_if(fresh, "Открыть экран"),
                                            )
                                            .clicked()
                                        {
                                            pick = Some(vec![(serial.to_owned(), tid.to_owned())]);
                                        }
                                        super::chrome::status_pill(
                                            ui,
                                            "Готов",
                                            super::chrome::StatusKind::Good,
                                        );
                                    } else {
                                        let msg = match row["status"].as_str() {
                                            Some("unauthorized") => "Нужно разрешение USB",
                                            Some("offline") => "Нет связи",
                                            Some("reconnecting") => "Восстанавливаем связь…",
                                            _ => "Проверьте USB",
                                        };
                                        super::chrome::status_pill(
                                            ui,
                                            msg,
                                            super::chrome::StatusKind::Warning,
                                        );
                                    }
                                });
                            });
                        });
                    }
                });
            });
        if let Some(targets) = pick {
            self.opening.embed(targets);
        }
    }

    pub(super) fn show_embedded(&mut self, ui: &mut egui::Ui) -> bool {
        let state = &mut self.opening;
        if !state.external.is_empty() {
            let restoring = state.restoring;
            state.external.retain(|(s, t)| {
                valid(&self.rows, s, t) && (restoring || self.screens.active(s, t))
            });
            if state.external.is_empty() {
                state.leave();
                return false;
            }
            if !state.restoring {
                let mut close = false;
                ui.horizontal(|ui| {
                    state.restoring = ui
                        .add_enabled(
                            state.external.len() <= 3,
                            egui::Button::new("Открыть внутри DroidHub"),
                        )
                        .on_disabled_hover_text("Встроенный режим рассчитан на три телефона")
                        .clicked();
                    close = ui
                        .add(crate::chrome::destructive("Закрыть экраны"))
                        .clicked();
                });
                if state.restoring || close {
                    for (s, t) in &state.external {
                        self.screens.stop_one(s, t);
                    }
                }
                if close {
                    state.leave();
                    self.page = 0;
                    return true;
                }
            }
            if state.restoring {
                if state
                    .external
                    .iter()
                    .any(|(s, t)| self.screens.active(s, t))
                {
                    ui.label("Закрываем отдельные окна…");
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                    return true;
                }
                let targets = std::mem::take(&mut state.external);
                state.embed(targets);
            } else {
                let external = state.external.iter().cloned().collect();
                self.screens.show(ui, &external, &self.tools.paths);
                return true;
            }
        }
        if !state.has_slots() {
            return false;
        }
        state.prune_slots(&self.rows);
        if let Some(since) = state.handoff {
            let mut blocked = Vec::new();
            state.slots.retain(|(target, _)| {
                let busy = target.iter().any(|(s, t)| self.screens.active(s, t));
                if busy {
                    blocked.extend(target.keys().cloned());
                }
                !busy
            });
            if !blocked.is_empty() {
                state.notify(format!(
                    "Уже открыты в отдельном окне или ждут открытия — {}",
                    blocked.join(", ")
                ));
            }
            if state
                .slots
                .iter()
                .any(|(target, _)| target.keys().any(|s| super::video::active(s)))
            {
                if since.elapsed() >= Duration::from_secs(5) {
                    state.leave();
                    state.notify(
                        "Не удалось переключиться с миниатюры на экран. Попробуйте ещё раз.".into(),
                    );
                    self.page = 0;
                } else {
                    ui.spinner();
                    ui.weak("Открываем экран…");
                    ui.ctx().request_repaint_after(Duration::from_millis(50));
                }
                return true;
            }
            state.handoff = None;
        }
        if state.slots.is_empty() {
            self.page = 0;
            return true;
        }
        let org = self.organizer.as_ref().unwrap();
        let phone_names = org.phone_names(&self.rows);
        let names: Vec<_> = state
            .slots
            .iter()
            .flat_map(|(targets, _)| targets.keys())
            .map(|serial| {
                phone_names
                    .get(serial)
                    .cloned()
                    .unwrap_or_else(|| serial.clone())
            })
            .collect();
        let mut close = false;
        let mut external = false;
        super::chrome::toolbar(ui, |ui| {
            super::chrome::trailing(ui, |ui| {
                close = ui
                    .add(crate::chrome::destructive(if names.len() == 1 {
                        "Закрыть экран"
                    } else {
                        "Закрыть все экраны"
                    }))
                    .clicked();
                external = ui
                    .add_enabled(
                        self.tools.paths.scrcpy.is_some(),
                        egui::Button::new(if names.len() == 1 {
                            "В отдельном окне"
                        } else {
                            "В отдельных окнах"
                        })
                        .frame(false),
                    )
                    .on_disabled_hover_text("Укажите путь к scrcpy в настройках")
                    .clicked();
                let title = inspector_title(&names);
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&title).font(super::chrome::bold(ui, 23.)),
                        )
                        .truncate(),
                    )
                    .on_hover_text(title);
                });
            });
        });
        if close {
            state.leave();
            self.page = 0;
            return true;
        }
        if external {
            let targets: Vec<_> = state.slots.iter().flat_map(|(t, _)| t.clone()).collect();
            if !self.screens.fits(&targets) {
                state.notify("Недостаточно свободных окон scrcpy.".into());
                return true;
            }
            state.leave();
            for (s, t) in &targets {
                self.screens.enqueue(s, t, &self.tools.paths);
            }
            state.external = targets;
            return true;
        }
        if let Some(index) = state.inspector.show(ui, &mut state.slots, &names) {
            state.slots.remove(index);
            state.inspector.remove(index);
            if state.slots.is_empty() {
                state.leave();
                self.page = 0;
            }
        } else if state.inspector.take_restart() {
            state.restart_slots();
            ui.ctx().request_repaint();
        }
        true
    }
    pub(super) fn screen_dialog(&mut self, ctx: &egui::Context, allowed: bool) {
        let Some(targets) = self.opening.pending.take() else {
            return;
        };
        if !allowed || self.page != 0 {
            return;
        }
        let current = targets.len() == self.selected.len()
            && targets
                .iter()
                .all(|(s, t)| self.selected.get(s) == Some(t) && valid(&self.rows, s, t));
        let n = targets.len();
        let mut accept = false;
        let mut cancel = false;
        let modal = crate::chrome::modal("screen-open").show(ctx, |ui| {
            ui.set_max_width(440.);
            ui.label(egui::RichText::new("Открытие экранов").font(crate::chrome::bold(ui, 17.5)));
            ui.add_space(6.);
            ui.label(format!("Готовых телефонов — {n}."));
            ui.label(
                "Вместе можно показать до трёх экранов. Открыть каждый телефон в отдельном окне?",
            );
            self.opening.notice(ui);
            let error = if !current {
                Some("Подключения изменились. Выберите телефоны заново.")
            } else if self.tools.paths.scrcpy.is_none() {
                Some("scrcpy не найден. Проверьте путь в настройках.")
            } else if !self.screens.fits(&targets) {
                Some("Лимит открытых окон — 20. Уменьшите выбор или закройте лишние окна.")
            } else {
                None
            };
            if let Some(text) = error {
                ui.colored_label(crate::chrome::colors().error, text);
            }
            ui.add_space(8.);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                accept = ui
                    .add_enabled(
                        error.is_none(),
                        crate::chrome::primary_if(error.is_none(), "Открыть отдельные окна"),
                    )
                    .clicked();
                cancel = ui.button("Изменить выбор").clicked();
            });
        });
        if cancel || modal.should_close() {
            self.opening.notify(format!(
                "Выбрано телефонов — {n}. Для просмотра рядом оставьте до трёх."
            ));
        } else if accept {
            for (s, t) in &targets {
                self.screens.enqueue(s, t, &self.tools.paths);
            }
            self.opening.external = targets;
            self.page = 0;
        } else {
            self.opening.pending = Some(targets);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;
    #[test]
    fn screen_plan_preserves_visible_order_and_limits_skip_details() {
        let mut marks = Marks::default();
        let mut selected = Targets::from([
            ("A".into(), "1".into()),
            ("B".into(), "2".into()),
            ("H".into(), "3".into()),
        ]);
        marks.mark(&mut selected, "U", None, true);
        marks.mark(&mut selected, "X", None, true);
        marks.filter(
            &mut selected,
            &BTreeSet::from(["A".into(), "B".into(), "U".into(), "X".into()]),
        );
        let a = json!({"serial":"A","transport":"1","status":"ready"});
        let b = json!({"serial":"B","transport":"2","status":"ready"});
        let u = json!({"serial":"U","status":"unauthorized"});
        let x = json!({"serial":"X","status":"offline"});
        let (targets, msg) = plan(&[&b, &u, &x, &a, &b], &selected, &marks, |s| {
            if s == "U" {
                "Тест".into()
            } else {
                String::new()
            }
        });
        assert_eq!(
            targets,
            vec![("B".into(), "2".into()), ("A".into(), "1".into())]
        );
        assert_eq!(
            msg,
            "Пропущено 3: Тест (подтвердите отладку USB), X (нет связи по USB) и ещё 1"
        );
    }
    #[test]
    fn more_than_three_waits_for_choice_without_starting_any_viewer() {
        let mut opening = Opening::default();
        let rows: Vec<_> = (1..=4)
            .map(|i| json!({"serial":format!("s{i}"),"transport":i.to_string(),"status":"ready"}))
            .collect();
        let targets = (1..=4).map(|i| (format!("s{i}"), i.to_string())).collect();
        assert!(!opening.request(
            &rows.iter().collect::<Vec<_>>(),
            &targets,
            &Marks::default(),
            |_| String::new()
        ));
        assert_eq!(opening.pending.unwrap().len(), 4);
        assert!(opening.slots.is_empty());
    }

    #[test]
    fn external_windows_survive_navigation_without_resuming_capture() {
        let mut opening = Opening::default();
        opening.external_window("A", "1");
        opening.restoring = true;
        opening.away();
        assert_eq!(opening.external, vec![("A".to_string(), "1".to_string())]);
        assert!(!opening.restoring);
        opening.leave();
        assert!(opening.external.is_empty());
    }
    #[test]
    fn restoring_does_not_follow_a_reconnected_phone() {
        let mut park = Park::default();
        park.rows = vec![json!({"serial":"A","transport":"2","status":"ready"})];
        park.selected.insert("A".into(), "2".into());
        park.opening.external = vec![("A".into(), "1".into())];
        park.opening.restoring = true;
        let _ = egui::Context::default().run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| assert!(!park.show_embedded(ui)));
        });
        assert!(
            !park.opening.has_slots()
                && park.opening.external.is_empty()
                && !park.opening.restoring
        );
    }
}

#[test]
fn pending_scrcpy_prevents_duplicate_inspector_without_changing_marks() {
    let mut park = Park::default();
    park.page = 4;
    park.rows = vec![serde_json::json!({"serial":"Q","transport":"1","usb":"2","status":"ready"})];
    park.selected.insert("unrelated".into(), "2".into());
    park.screens.enqueue("Q", "1", &Default::default());
    park.opening.embed(vec![("Q".into(), "1".into())]);
    let _ = egui::Context::default().run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            park.show_embedded(ui);
        });
    });
    assert!(!park.opening.has_slots());
    assert_eq!(park.page, 0);
    assert_eq!(park.selected.get("unrelated").unwrap(), "2");
    assert!(park.screens.active("Q", "1"));
}

#[test]
fn inspector_title_preserves_the_slot_order() {
    assert_eq!(inspector_title(&["Один".into()]), "Управление: Один");
    assert_eq!(
        inspector_title(&["Б".into(), "A".into()]),
        "Управление (2): Б | A"
    );
}

#[test]
fn disconnected_slot_is_removed_without_rebinding_to_new_transport() {
    let mut state = Opening::default();
    state.embed(vec![("A".into(), "1".into()), ("B".into(), "2".into())]);
    state.prune_slots(&[
        serde_json::json!({"serial":"A","transport":"3","usb":"1","status":"ready"}),
        serde_json::json!({"serial":"B","transport":"2","usb":"2","status":"ready"}),
    ]);
    assert_eq!(state.slots.len(), 1);
    assert_eq!(state.slots[0].0["B"], "2");
}

#[test]
fn restarting_the_inspector_preserves_slot_order_and_waits_for_old_streams() {
    let mut state = Opening::default();
    let targets = vec![("B".to_string(), "2".to_string()), ("A".into(), "1".into())];
    state.embed(targets.clone());
    state.handoff = None;
    state.restart_slots();
    assert!(state.handoff.is_some());
    assert_eq!(state.count(), 2);
    assert_eq!(
        state
            .slots
            .iter()
            .flat_map(|(t, _)| t.clone())
            .collect::<Vec<_>>(),
        targets
    );
}

#[test]
fn park_single_screen_uses_highlighted_row_and_rejects_retargeted_click() {
    use egui::{Event, PointerButton, Pos2, Rect};
    let ctx = egui::Context::default();
    super::chrome::theme(&ctx);
    let mut park = Park {
        updated: Some(Instant::now()),
        table_view: true,
        organizer: Some(super::organizer::Organizer::new(None)),
        rows: vec![
            serde_json::json!({"serial":"A","transport":"7","usb":"1","status":"ready","model":"Alpha"}),
            serde_json::json!({"serial":"B","transport":"8","usb":"2","status":"ready","model":"Beta"}),
        ],
        selected: Targets::from([("B".into(), "8".into())]),
        ..Default::default()
    };
    let frame = |park: &mut Park, events| {
        let out = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000., 620.))),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| park.content(ui, "Парк", true));
            },
        );
        out.shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let draw = |park: &mut Park| {
        frame(park, vec![]);
        let labels = frame(park, vec![]);
        let pos = labels
            .iter()
            .find(|(t, _)| t.starts_with("Экран · "))
            .unwrap()
            .1
            + egui::vec2(6., 6.);
        (pos, labels)
    };
    let click = |park: &mut Park, pos, pressed| {
        frame(
            park,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            ],
        );
    };
    let (pos, _) = draw(&mut park);
    let first = park.current_row.unwrap();
    park.rows.reverse();
    draw(&mut park);
    assert_eq!(park.current_row, Some(first));
    click(&mut park, pos, true);
    park.search = "Beta".into();
    draw(&mut park);
    click(&mut park, pos, false);
    assert_eq!(park.page, 0);
    assert!(!park.opening.has_slots());
    assert_ne!(park.current_row, Some(first));
    park.search = "Alpha".into();
    let (pos, labels) = draw(&mut park);
    assert!(labels
        .iter()
        .any(|(t, _)| t == "Выбрано 0 (скрыто 1) · Недоступно 0"));
    park.updated = Some(Instant::now() - Duration::from_secs(10));
    draw(&mut park);
    click(&mut park, pos, true);
    click(&mut park, pos, false);
    assert_eq!(park.page, 0);
    park.updated = Some(Instant::now());
    draw(&mut park);
    click(&mut park, pos, true);
    click(&mut park, pos, false);
    assert_eq!(park.page, 4);
    assert_eq!(park.opening.slots.len(), 1);
    assert_eq!(
        park.opening.slots[0].0,
        Targets::from([("A".into(), "7".into())])
    );
    park.marks.filter(
        &mut park.selected,
        &["A".into(), "B".into()].into_iter().collect(),
    );
    assert_eq!(park.selected, Targets::from([("B".into(), "8".into())]));
}

#[test]
fn choose_screens_renders_compact_row_without_vertical_stretch() {
    let ctx = egui::Context::default();
    crate::chrome::theme(&ctx);
    let mut park = Park {
        page: 4,
        updated: Some(Instant::now()),
        organizer: Some(super::organizer::Organizer::new(None)),
        rows: vec![
            serde_json::json!({"serial":"3113312030003332","transport":"1","usb":"1","status":"ready","model":"RMX3690"}),
        ],
        ..Default::default()
    };
    let mut labels = Vec::new();
    for _ in 0..2 {
        let out = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100., 820.),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| park.choose_screens(ui, true));
            },
        );
        labels = out
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos)),
                _ => None,
            })
            .collect();
    }
    let phone_pos = labels
        .iter()
        .find(|(t, _)| t == "RMX3690")
        .expect("phone row")
        .1;
    let btn_pos = labels
        .iter()
        .find(|(t, _)| t == "Открыть экран")
        .expect("open button")
        .1;
    assert!(
        phone_pos.y < 180.,
        "phone row should stay near top, got y={}",
        phone_pos.y
    );
    assert!(
        btn_pos.y < 180. && btn_pos.x > phone_pos.x + 200.,
        "open button should align on the right of the compact row, got {btn_pos:?}"
    );
}
