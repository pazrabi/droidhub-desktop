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

pub(super) struct Card {
    serial: String,
    model: String,
    tid: Option<String>,
    last_seen: Instant,
    reading: Option<Reading>,
    pending: Option<Receiver<Option<Reading>>>,
    failed: bool,
    stale: bool,
    check: Option<Receiver<Activity>>,
    checked: Option<Instant>,
    activity: Activity,
}
impl Card {
    pub(super) fn new(row: &Value) -> Self {
        Self {
            serial: row["serial"].as_str().unwrap_or_default().into(),
            model: row["model"].as_str().unwrap_or("—").into(),
            tid: None,
            last_seen: Instant::now(),
            reading: None,
            pending: None,
            failed: false,
            stale: false,
            check: None,
            checked: None,
            activity: Activity::Unknown,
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
        let mut open = true;
        egui::Window::new("Карточка телефона")
            .id(egui::Id::new(("phone_card", &self.serial)))
            .open(&mut open)
            .default_width(430.)
            .vscroll(true)
            .collapsible(false)
            .show(ctx, |ui| self.content(ui, park, allowed));
        open && park.page == 0
    }
    fn content(&mut self, ui: &mut egui::Ui, park: &mut Park, allowed: bool) {
        let mut matches = park.rows.iter().filter(|r| r["serial"] == self.serial);
        let row = matches.next();
        let status = if park.error.is_some() {
            "error"
        } else if matches.next().is_some() {
            "conflict"
        } else {
            row.and_then(|r| r["status"].as_str()).unwrap_or("missing")
        };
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
            if let Some(at) = park.updated {
                self.last_seen = at;
            }
            if status != "conflict" {
                self.model = r["model"].as_str().unwrap_or("—").into();
            }
        }
        let org = park.organizer.as_mut().unwrap();
        let alias = org.alias(&self.serial);
        ui.heading(if alias.is_empty() {
            &self.model
        } else {
            &alias
        });
        ui.monospace(&self.serial);
        let groups = org.memberships(&self.serial);
        egui::Grid::new("card_info").num_columns(2).show(ui, |ui| {
            ui.label("Модель");
            ui.label(&self.model);
            ui.end_row();
            ui.label("Группы");
            ui.label(if groups.is_empty() {
                "—".into()
            } else {
                groups.join(", ")
            });
            ui.end_row();
            ui.label("USB");
            if let Some(msg) = blocked(status) {
                ui.label(msg);
            } else {
                ui.label(format!(
                    "Готов · {} · ID {}",
                    row.and_then(|v| v["usb"].as_str()).unwrap_or("—"),
                    tid.unwrap_or("—")
                ));
            }
            ui.end_row();
            ui.label("Последний ответ");
            ui.label(format!("{} с назад", self.last_seen.elapsed().as_secs()));
            ui.end_row();
            if allowed {
                ui.label("Hub");
                ui.label(park.hub.card_status(&self.serial));
                ui.end_row();
                ui.label("Сценарии");
                ui.label(match self.activity {
                    Activity::Idle => "Нет активных заданий",
                    Activity::Running => "В работе",
                    Activity::Queued => "В очереди",
                    Activity::Unknown if self.checked.is_none() => "Проверка…",
                    Activity::Unknown => "Журнал недоступен",
                });
                ui.end_row();
                ui.label("Заряд");
                ui.label(self.reading.as_ref().map_or_else(
                    || "Нет замера".to_owned(),
                    |v| {
                        format!(
                            "{} % · {} с назад{}",
                            v.level,
                            v.at.elapsed().as_secs(),
                            if self.stale {
                                " · устарело"
                            } else {
                                ""
                            }
                        )
                    },
                ));
                ui.end_row();
            }
        });
        if status != "conflict" {
            ui.push_id("card_alias", |ui| org.edit_alias(ui, &self.serial));
        }
        ui.separator();
        if row.is_some() && ui.button("Отчёт USB по телефону").clicked() {
            park.setup.select_device(self.serial.clone());
            park.page = 6;
            return;
        }
        if !allowed {
            ui.weak("Режим просмотра");
            return;
        }
        let Some(tid) = tid else { return };
        let idle = self.activity == Activity::Idle
            && self
                .checked
                .is_some_and(|t| t.elapsed() < Duration::from_secs(5));
        let current = park
            .updated
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5));
        if self.failed {
            ui.colored_label(
                egui::Color32::GOLD,
                "Не удалось обновить заряд. Проверьте подключение.",
            );
        }
        if self.pending.is_some() {
            ui.spinner();
        }
        ui.add_enabled_ui(idle && current && self.pending.is_none(), |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Обновить заряд").clicked() {
                    let serial = self.serial.clone();
                    let tid = tid.to_owned();
                    self.pending = Some(spawn(ui.ctx(), move || battery(&serial, &tid)));
                }
                let scripts = ui.button("Проверить телефон").clicked();
                let screen = ui.button("Экран").clicked();
                let scrcpy = ui
                    .add_enabled(
                        park.tools.paths.scrcpy.is_some(),
                        egui::Button::new("Окно scrcpy"),
                    )
                    .clicked();
                let network = ui.button("Сеть").clicked();
                if scripts || screen || scrcpy || network {
                    park.marks.clear();
                    park.selected =
                        std::collections::BTreeMap::from([(self.serial.clone(), tid.to_owned())]);
                    park.page = if scripts {
                        park.actions.choose_phone_diagnostics();
                        park.workspace.reset(&park.rows, &park.selected);
                        park.scripts_tab = 3;
                        1
                    } else if network {
                        2
                    } else {
                        if scrcpy {
                            park.screens.enqueue(&self.serial, tid, &park.tools.paths);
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
