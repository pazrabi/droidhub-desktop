use super::{history, runner, Park};
use droidhub_core::{
    diagnostics::parse_battery_level,
    usb::{Device, Session},
};
use eframe::egui;
use serde_json::Value;
use std::{
    path::Path,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Activity {
    Idle,
    Queued,
    Running,
    Unknown,
}
fn activity(path: &Path, serial: &str) -> Activity {
    if matches!(path.try_exists(), Ok(false)) {
        return Activity::Idle;
    }
    let Some(db) = path.to_str().and_then(|s| history::open_db(s).ok()) else {
        return Activity::Unknown;
    };
    let state=db.query_row("SELECT COALESCE(MAX(CASE WHEN t.status='running' THEN 2 WHEN r.status='running' AND q.run_id IS NULL THEN 2 ELSE 1 END),0)
        FROM run_targets t JOIN runs r USING(run_id) LEFT JOIN run_dispatch_queue q USING(run_id)
        WHERE t.device_id=?1 AND t.status IN ('queued','running') AND r.status IN ('queued','running')",[serial],|r|r.get::<_,i64>(0));
    match state {
        Ok(0) => Activity::Idle,
        Ok(1) => Activity::Queued,
        Ok(2) => Activity::Running,
        _ => Activity::Unknown,
    }
}

struct Reading {
    level: u8,
    at: Instant,
    guard: Session,
}
fn battery(serial: &str, tid: &str) -> Option<Reading> {
    let guard = Session::open().ok()?;
    let raw = Device::new(serial, tid)
        .read("battery", &Value::Null)
        .ok()?;
    guard.check().ok()?;
    let level = parse_battery_level(&raw)?;
    Some(Reading {
        level,
        at: Instant::now(),
        guard,
    })
}
fn spawn<T: Send + 'static>(
    ctx: &egui::Context,
    job: impl FnOnce() -> T + Send + 'static,
) -> Receiver<T> {
    let ctx = ctx.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(job());
        ctx.request_repaint();
    });
    rx
}
fn blocked(status: &str) -> Option<&'static str> {
    match status {
        "ready" => None,
        "offline" => Some("Телефон не отвечает через ADB."),
        "unauthorized" => Some("Подтвердите USB-отладку на телефоне."),
        "conflict" => Some("Конфликт серийного номера или транспорта. Проверьте подключения."),
        "missing" => Some("Подключите телефон по USB."),
        "error" => Some("Нет актуального ответа ADB."),
        _ => Some("USB-подключение не подтверждено."),
    }
}

fn charge_label(value: Option<(u8, bool)>, muted: egui::Color32) -> (String, egui::Color32) {
    match value {
        None => ("—".into(), muted),
        Some((level, true)) => (
            format!("{level}% · старые данные"),
            crate::chrome::colors().warning,
        ),
        Some((level, false)) => (
            format!("{level}%"),
            if level < 20 {
                crate::chrome::colors().error
            } else {
                crate::chrome::colors().good
            },
        ),
    }
}

pub(super) struct Card {
    serial: String,
    model: String,
    tid: Option<String>,
    reading: Option<Reading>,
    pending: Option<Receiver<Option<Reading>>>,
    failed: bool,
    stale: bool,
    check: Option<Receiver<Activity>>,
    checked: Option<Instant>,
    activity: Activity,
    editing: bool,
}
impl Card {
    pub(super) fn new(row: &Value) -> Self {
        Self {
            serial: row["serial"].as_str().unwrap_or_default().into(),
            model: row["model"].as_str().unwrap_or("—").into(),
            tid: None,
            reading: None,
            pending: None,
            failed: false,
            stale: false,
            check: None,
            checked: None,
            activity: Activity::Unknown,
            editing: false,
        }
    }
    fn sync_transport(&mut self, tid: Option<&str>) {
        if self.tid.as_deref() != tid {
            self.tid = tid.map(str::to_owned);
            self.pending = None;
            self.failed = false;
            self.stale = self.reading.is_some();
            self.check = None;
            self.checked = None;
            self.activity = Activity::Unknown;
        }
    }
    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.check {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => (),
                result => {
                    self.activity = result.unwrap_or(Activity::Unknown);
                    self.checked = Some(Instant::now());
                    self.check = None;
                }
            }
        }
        if self.check.is_none()
            && self
                .checked
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
        {
            let serial = self.serial.clone();
            self.check = Some(spawn(ctx, move || activity(&runner::path(), &serial)));
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => (),
                reply => {
                    self.pending = None;
                    if let Some(r) = reply.ok().flatten().filter(|v| v.guard.check().is_ok()) {
                        self.reading = Some(r);
                        self.failed = false;
                        self.stale = false;
                    } else {
                        self.failed = true;
                        self.stale = true;
                    }
                }
            }
        }
        if let Some(v) = &self.reading {
            self.stale |= v.at.elapsed() >= Duration::from_secs(60) || v.guard.check().is_err();
        }
        ctx.request_repaint_after(Duration::from_secs(1));
    }
    pub(super) fn show(&mut self, ctx: &egui::Context, park: &mut Park, allowed: bool) -> bool {
        let modal =
            crate::chrome::modal(egui::Id::new(("phone_card", &self.serial))).show(ctx, |ui| {
                ui.set_width(470.);
                ui.set_max_height((ctx.screen_rect().height() - 60.).clamp(200., 520.));
                let close = ui
                    .horizontal(|ui| {
                        ui.strong("Карточка телефона");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.button("Закрыть").clicked()
                        })
                        .inner
                    })
                    .inner;
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(470.)
                    .show(ui, |ui| self.content(ui, park, allowed, None));
                close
            });
        !modal.inner && !modal.should_close() && park.page == 0
    }
    pub(super) fn preview(&self, ui: &mut egui::Ui, park: &Park, allowed: bool) {
        // The inspector reuses the grid texture, never opening a second USB stream.
        egui::SidePanel::left("inspector-preview")
            .exact_width(184.)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new())
            .show_inside(ui, |ui| {
                let rect = egui::Rect::from_center_size(
                    ui.max_rect().center(),
                    egui::vec2(170., ui.available_height().min(372.)),
                );
                ui.painter()
                    .rect_filled(rect, 14., super::chrome::colors().inset);
                ui.painter().rect_stroke(
                    rect,
                    14.,
                    egui::Stroke::new(1_f32, super::chrome::colors().line),
                    egui::StrokeKind::Inside,
                );
                let mut rows = park.rows.iter().filter(|r| r["serial"] == self.serial);
                let row = rows.next();
                let state = if rows.next().is_some() {
                    "conflict"
                } else {
                    row.and_then(|r| r["status"].as_str()).unwrap_or("missing")
                };
                let tid = row
                    .and_then(|r| r["transport"].as_str())
                    .unwrap_or_default();
                if allowed
                    && park.error.is_none()
                    && park
                        .updated
                        .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
                    && super::park_selection::valid(&park.rows, &self.serial, tid)
                {
                    if let Some(tile) = park.thumbnails.tile(&self.serial, tid) {
                        let mut preview =
                            ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(
                                egui::Layout::centered_and_justified(egui::Direction::TopDown),
                            ));
                        preview.set_clip_rect(rect.intersect(ui.clip_rect()));
                        tile.show(&mut preview);
                        return;
                    }
                }
                super::chrome::preview_hint(ui, rect, state, row.is_none());
            });
    }
    pub(super) fn docked(&mut self, ui: &mut egui::Ui, park: &mut Park, allowed: bool) -> bool {
        let mut close = false;
        let bottom = ui.max_rect().bottom();
        egui::ScrollArea::vertical()
            .id_salt(("details", &self.serial))
            .show(ui, |ui| {
                self.content(ui, park, allowed, Some((&mut close, bottom)))
            });
        !close && park.page == 0
    }
    fn content(
        &mut self,
        ui: &mut egui::Ui,
        park: &mut Park,
        allowed: bool,
        dock: Option<(&mut bool, f32)>,
    ) {
        let mut matches = park.rows.iter().filter(|r| r["serial"] == self.serial);
        let row = matches.next();
        let mut status = if park.error.is_some() {
            "error"
        } else if matches.next().is_some() {
            "conflict"
        } else {
            row.and_then(|r| r["status"].as_str()).unwrap_or("missing")
        };
        if status == "ready" {
            if droidhub_core::pilot_usb::presence(&park.rows, &self.serial) != Some(true) {
                status = "unverified";
            } else if !super::park_selection::valid(
                &park.rows,
                &self.serial,
                row.and_then(|r| r["transport"].as_str())
                    .unwrap_or_default(),
            ) {
                status = "conflict";
            }
        }
        let tid = row
            .filter(|_| status == "ready")
            .and_then(|r| r["transport"].as_str());
        self.sync_transport(tid);
        if allowed {
            self.poll(ui.ctx());
            if let (Some(t), Some(reading)) = (tid, &self.reading) {
                park.marks
                    .measured(&self.serial, t, reading.level, reading.at, self.stale);
            }
        }
        if let Some(r) = row {
            if status != "conflict" {
                self.model = r["model"].as_str().unwrap_or("—").into();
            }
        }
        let org = park.organizer.as_mut().unwrap();
        let alias = org.alias(&self.serial);
        let hotkey = |key| {
            !self.editing
                && !ui.ctx().wants_keyboard_input()
                && ui.input(|i| i.modifiers.is_none() && i.key_pressed(key))
        };
        let rename = hotkey(egui::Key::R);
        let report = hotkey(egui::Key::D);
        let check = hotkey(egui::Key::C);
        let screen_key = hotkey(egui::Key::S);
        let mut focus = false;
        let bottom = dock.as_ref().map(|(_, y)| *y);
        ui.horizontal(|ui| {
            let name = if !alias.is_empty() {
                &alias
            } else if self.model != "—" {
                &self.model
            } else {
                &self.serial
            };
            crate::chrome::trailing(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 4.;
                if let Some((close, _)) = dock {
                    *close = ui
                        .add_sized([26., 26.], egui::Button::new("×").frame(false))
                        .on_hover_text("Закрыть карточку · Esc")
                        .clicked();
                }
                if status != "conflict"
                    && (ui
                        .button(if self.editing {
                            "Скрыть"
                        } else {
                            "Имя…"
                        })
                        .on_hover_text("Изменить имя · R")
                        .clicked()
                        || rename)
                {
                    self.editing = !self.editing;
                    focus = self.editing;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(name).font(super::chrome::bold(ui, 16.5)),
                        )
                        .truncate(),
                    )
                    .on_hover_text(name);
                });
            });
        });
        ui.horizontal(|ui| {
            let (badge, color) = match self.activity {
                _ if !allowed => ("Просмотр", crate::chrome::colors().muted),
                Activity::Idle => ("Свободен", crate::chrome::colors().good),
                Activity::Running | Activity::Queued => ("Занят", crate::chrome::colors().warning),
                Activity::Unknown if self.checked.is_none() => {
                    ("Проверка…", crate::chrome::colors().muted)
                }
                Activity::Unknown => ("Журнал недоступен", crate::chrome::colors().warning),
            };

            crate::chrome::trailing(ui, |ui| {
                crate::chrome::pill(
                    ui,
                    badge,
                    color,
                    crate::chrome::colors().control,
                    crate::chrome::colors().line,
                );
                let subtitle = if alias.is_empty() {
                    self.serial.clone()
                } else {
                    format!("{} · {}", self.model, self.serial)
                };
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(egui::RichText::new(&subtitle).small().weak()).truncate(),
                    )
                    .on_hover_text(subtitle);
                });
            });
        });
        if self.editing && status != "conflict" {
            ui.push_id(("card_alias", &self.serial), |ui| {
                org.edit_alias(ui, &self.serial, focus)
            });
        }
        let groups = org.memberships(&self.serial);
        ui.separator();
        egui::Grid::new("card_info")
            .num_columns(2)
            .spacing([8., 5.])
            .max_col_width((ui.available_width() * 0.52).min(230.))
            .show(ui, |ui| {
                ui.weak("Группы");
                ui.add(
                    egui::Label::new(if groups.is_empty() {
                        "Без группы".into()
                    } else {
                        groups.join(", ")
                    })
                    .wrap(),
                );
                ui.end_row();
                ui.weak("USB");
                ui.colored_label(
                    match status {
                        "ready" => crate::chrome::colors().good,
                        "unauthorized" | "conflict" => crate::chrome::colors().warning,
                        _ => ui.visuals().weak_text_color(),
                    },
                    match status {
                        "ready" => "Готов · USB",
                        "unauthorized" => "Ждёт авторизации",
                        "offline" => "Офлайн",
                        "conflict" => "Неоднозначная запись ADB",
                        "missing" | "error" => "Нет связи",
                        _ => "USB не подтверждён",
                    },
                )
                .on_hover_text(format!(
                    "{} · ID {}",
                    row.and_then(|r| r["usb"].as_str()).unwrap_or("—"),
                    tid.unwrap_or("—")
                ));
                ui.end_row();
                ui.weak("Hub");
                let hub = park.hub.card_status(&self.serial);
                ui.colored_label(
                    if hub == "Недоступен" {
                        crate::chrome::colors().error
                    } else {
                        ui.visuals().text_color()
                    },
                    hub,
                );
                ui.end_row();
                ui.weak("Заряд");
                let charge = park.marks.charge_value(
                    &self.serial,
                    tid.unwrap_or_default(),
                    park.hub.inventory(&park.rows).charge(&self.serial),
                );
                let (text, color) = charge_label(charge, ui.visuals().weak_text_color());
                ui.colored_label(color, text);
                ui.end_row();
                ui.weak("Инструменты");
                let found = |yes| {
                    if yes {
                        "найден"
                    } else {
                        "не найден"
                    }
                };
                ui.label(format!(
                    "ADB {} · scrcpy {}",
                    found(park.tools.paths.adb.is_some()),
                    found(park.tools.paths.scrcpy.is_some())
                ));
                ui.end_row();
                let seen = park.marks.seen_at(&self.serial);
                if seen != "—" {
                    ui.weak("Наблюдение");
                    ui.label(seen);
                    ui.end_row();
                }
            });
        if let Some(reason) = blocked(status).or(match self.activity {
            Activity::Queued => Some("Проверка телефона в очереди."),
            Activity::Running => Some("Дождитесь завершения проверки телефона."),
            _ => None,
        }) {
            ui.colored_label(crate::chrome::colors().warning, reason);
        }
        ui.separator();
        let current = park
            .updated
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5));
        let idle = self.activity == Activity::Idle
            && self
                .checked
                .is_some_and(|t| t.elapsed() < Duration::from_secs(5));
        let enabled = allowed && idle && current && self.pending.is_none() && tid.is_some();
        if let Some(y) = bottom {
            let reserve = if allowed { 156. } else { 112. };
            ui.add_space((y - ui.cursor().top() - reserve).max(0.));
        }
        let width = ui.available_width();
        let screen = ui
            .vertical_centered(|ui| {
                let button = crate::chrome::primary_if(
                    enabled,
                    egui::RichText::new("Открыть экран").font(super::chrome::bold(ui, 14.)),
                )
                .min_size(egui::vec2(width, 32.));
                ui.add_enabled(enabled, button)
                    .on_hover_text("Открыть экран · S")
                    .clicked()
            })
            .inner;
        let (scripts, network) = ui
            .horizontal(|ui| {
                let size = egui::vec2((width - ui.spacing().item_spacing.x) / 2., 30.);
                let scripts = ui
                    .add_enabled(enabled, egui::Button::new("Проверить").min_size(size))
                    .on_hover_text("Настроить проверку · C")
                    .clicked();
                let network = ui
                    .add_enabled(enabled, egui::Button::new("Сеть…").min_size(size))
                    .clicked();
                (scripts, network)
            })
            .inner;
        let export = ui
            .vertical_centered(|ui| {
                ui.add_enabled(
                    row.is_some(),
                    egui::Button::new("Экспорт отчёта…").min_size(egui::vec2(width, 28.)),
                )
                .on_hover_text("D · Открыть подготовку отчёта USB")
                .clicked()
            })
            .inner;
        if row.is_some() && (export || report) {
            park.setup.select_device(self.serial.clone());
            park.page = 6;
            return;
        }
        if !allowed {
            return;
        }
        let Some(tid) = tid else { return };
        if self.failed {
            ui.colored_label(
                crate::chrome::colors().warning,
                "Не удалось обновить заряд. Проверьте подключение.",
            );
        }
        if self.pending.is_some() {
            ui.spinner();
        }
        ui.add_enabled_ui(enabled, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Обновить заряд").clicked() {
                    let serial = self.serial.clone();
                    let tid = tid.to_owned();
                    self.pending = Some(spawn(ui.ctx(), move || battery(&serial, &tid)));
                }
                let scripts = scripts || check;
                let screen = screen || screen_key;
                let scrcpy = ui
                    .add_enabled(
                        park.tools.paths.scrcpy.is_some(),
                        egui::Button::new("Окно scrcpy"),
                    )
                    .clicked();
                if enabled && network {
                    park.network_selected =
                        std::collections::BTreeMap::from([(self.serial.clone(), tid.to_owned())]);
                    park.network.cascades_tab = false;
                    park.page = 2;
                } else if enabled && (scripts || screen || scrcpy) {
                    park.page = if scripts {
                        park.actions.choose_phone_diagnostics();
                        park.workspace.reset(
                            &park.rows,
                            &std::collections::BTreeMap::from([(
                                self.serial.clone(),
                                tid.to_owned(),
                            )]),
                        );
                        park.scripts_tab = 3;
                        1
                    } else {
                        if scrcpy {
                            park.screens.enqueue(&self.serial, tid, &park.tools.paths);
                            if park.screens.active(&self.serial, tid) {
                                park.opening.external_window(&self.serial, tid);
                            }
                        } else {
                            park.opening
                                .embed(vec![(self.serial.clone(), tid.to_owned())]);
                        }
                        4
                    };
                }
            });
        });
        if !current {
            ui.weak("Дождитесь обновления USB.");
        }
        if park.tools.paths.scrcpy.is_none() {
            ui.weak("Укажите путь к scrcpy в диагностике USB для отдельного окна. Встроенный просмотр доступен без scrcpy.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn charge_follows_park_and_marks_old_measurements() {
        let mut park = Park::default();
        let muted = crate::chrome::colors().muted;
        park.marks.measured("A", "1", 19, Instant::now(), false);
        let display = |tid, hub| charge_label(park.marks.charge_value("A", tid, hub), muted);
        assert_eq!(
            display("1", None),
            ("19%".into(), crate::chrome::colors().error)
        );
        assert_eq!(
            display("2", None),
            (
                "19% · старые данные".into(),
                crate::chrome::colors().warning
            )
        );
        assert_eq!(
            display("2", Some(("20%", false))),
            ("20%".into(), crate::chrome::colors().good)
        );
        assert_eq!(charge_label(None, muted), ("—".into(), muted));
    }

    #[test]
    fn card_keys_respect_view_mode_and_name_editor() {
        use egui::{Key, Modifiers};
        let row = json!({"serial":"A","transport":"7","usb":"1","status":"ready"});
        let mut park = Park {
            demo: true,
            rows: vec![row.clone()],
            organizer: Some(super::super::organizer::Organizer::new(None)),
            ..Default::default()
        };
        let mut card = Card::new(&row);
        let ctx = egui::Context::default();
        let frame = |park: &mut Park, card: &mut Card, key: Option<Key>| {
            let mut input = egui::RawInput::default();
            if let Some(key) = key {
                input.events.push(egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                });
            }
            let _ = ctx.run(input, |ctx| {
                card.show(ctx, park, false);
            });
        };
        frame(&mut park, &mut card, None);
        assert_eq!(card.tid.as_deref(), Some("7"));
        for key in [Key::C, Key::S, Key::R, Key::D] {
            frame(&mut park, &mut card, Some(key));
        }
        assert!(card.editing);
        assert_eq!(park.page, 0);
        assert!(park.selected.is_empty());
        park.rows
            .push(json!({"serial":"B","transport":"7","usb":"2","status":"ready"}));
        frame(&mut park, &mut card, None);
        assert_eq!(card.tid, None);
        park.rows.pop();
        park.rows[0]["usb"] = Value::Null;
        frame(&mut park, &mut card, None);
        assert_eq!(card.tid, None);
    }
    #[test]
    fn queue_is_scoped_to_serial_and_excludes_finished_targets() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("runs.sqlite3");
        assert_eq!(activity(&p, "a"), Activity::Idle);
        assert!(!p.exists());
        let journal = droidhub_core::journal::Journal::open(&p).unwrap();
        let req = json!({"scenario":"readiness","version":"1.0.0","params":{},"bindings":{"a":"1","b":"2"}});
        journal.enqueue("rust-1", &req).unwrap();
        assert_eq!(activity(&p, "a"), Activity::Queued);
        assert_eq!(activity(&p, "other"), Activity::Idle);
        let db = rusqlite::Connection::open(&p).unwrap();
        db.execute_batch("DELETE FROM run_dispatch_queue;UPDATE runs SET status='running';UPDATE run_targets SET status='succeeded' WHERE device_id='a'").unwrap();
        assert_eq!(activity(&p, "b"), Activity::Running);
        assert_eq!(activity(&p, "a"), Activity::Idle);
        db.execute_batch("DROP TABLE run_targets").unwrap();
        assert_eq!(activity(&p, "a"), Activity::Unknown);
    }
    #[test]
    fn lost_or_changed_transport_drops_pending_reply() {
        let mut card = Card::new(&json!({"serial":"a","model":"X"}));
        for next in [None, Some("2")] {
            card.sync_transport(Some("1"));
            let (tx, rx) = mpsc::channel();
            card.pending = Some(rx);
            card.activity = Activity::Idle;
            card.sync_transport(Some("1"));
            assert!(card.pending.is_some());
            card.sync_transport(next);
            assert!(tx.send(None).is_err());
            assert_eq!(card.activity, Activity::Unknown);
        }
    }
    #[test]
    fn only_ready_has_no_blocker() {
        for state in [
            "error",
            "offline",
            "unauthorized",
            "unsupported",
            "conflict",
            "missing",
            "unexpected",
        ] {
            assert!(blocked(state).is_some());
        }
        assert!(blocked("ready").is_none());
    }
}
