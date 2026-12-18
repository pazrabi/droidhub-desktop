//! Read-only view of a Desktop plan file explicitly chosen by the operator.
use chrono::{Local, NaiveDate};
use eframe::egui;
use serde_json::Value;
use std::{io::Read, path::Path};

const INVALID: &str = "Сохранённый многодневный план содержит некорректные данные.";
const LIMIT: u64 = 4 * 1024 * 1024;
#[derive(Debug, PartialEq)]
struct Plan {
    device: String,
    completed: u64,
    days: u64,
    paused: bool,
    last: Option<NaiveDate>,
    last_at: Option<chrono::DateTime<Local>>,
    manual: bool,
    sessions: Vec<(u64, NaiveDate)>,
    next: Option<chrono::DateTime<Local>>,
}
impl Plan {
    fn state(&self, today: NaiveDate) -> &'static str {
        if self.paused {
            "План на паузе"
        } else if self.manual {
            "Вручную"
        } else if self.last == Some(today) {
            "Пауза до следующего дня"
        } else {
            "Ожидает запуска"
        }
    }
}

fn read(path: &Path) -> Result<Vec<Plan>, &'static str> {
    const MISSING: &str = "Выберите доступный файл планов Desktop.";
    if !path.is_absolute() || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(MISSING);
    }
    let mut raw = zeroize::Zeroizing::new(Vec::new());
    std::fs::File::open(path)
        .map_err(|_| MISSING)?
        .take(LIMIT + 1)
        .read_to_end(&mut raw)
        .map_err(|_| MISSING)?;
    if raw.len() as u64 > LIMIT {
        return Err("Файл планов больше 4 МБ.");
    }
    parse(&raw)
}

fn parse(raw: &[u8]) -> Result<Vec<Plan>, &'static str> {
    let data: Value = serde_json::from_slice(raw).map_err(|_| INVALID)?;
    let mut items = Vec::new();
    for (key, plan) in data.as_object().ok_or(INVALID)? {
        if !plan.is_object() {
            return Err(INVALID);
        }
        if matches!(plan["status"].as_str(), Some("completed" | "cancelled")) {
            continue;
        }
        let device = plan["device_id"]
            .as_str()
            .filter(|s| droidhub_core::pilot_usb::local(s))
            .ok_or(INVALID)?;
        let completed = plan["completed_days"].as_u64().ok_or(INVALID)?;
        let days = plan["target_days"]
            .as_u64()
            .filter(|d| *d > 0)
            .ok_or(INVALID)?;
        if key.is_empty() {
            return Err(INVALID);
        }
        if completed >= days {
            continue;
        }
        let last = plan["last_session_date"]
            .as_str()
            .and_then(|s| s.parse().ok());
        let timestamp = |key: &str| {
            plan[key]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.with_timezone(&Local))
        };
        let manual = match plan.get("auto_continue") {
            None => false,
            Some(Value::Bool(b)) => !*b,
            _ => return Err(INVALID),
        };
        let sessions = plan["history"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .take(60)
            .filter_map(|row| {
                let day = row["day"].as_u64().filter(|d| *d > 0 && *d <= completed)?;
                Some((day, row["date"].as_str()?.parse::<NaiveDate>().ok()?))
            })
            .collect();
        let paused = match &plan["paused"] {
            Value::Null => false,
            Value::Bool(b) => *b,
            _ => return Err(INVALID),
        };
        items.push(Plan {
            device: device.to_owned(),
            completed,
            days,
            paused,
            last,
            last_at: timestamp("last_session_at"),
            sessions,
            manual,
            next: if paused || manual {
                None
            } else {
                timestamp("next_session_at")
            },
        });
    }
    items.sort_by(|a, b| (a.paused, &a.device).cmp(&(b.paused, &b.device)));
    Ok(items)
}

#[derive(Default)]
pub(super) struct SavedPlans {
    path: String,
    result: Option<Result<Vec<Plan>, &'static str>>,
}
impl SavedPlans {
    pub(super) fn show(&mut self, ui: &mut egui::Ui, alias: impl Fn(&str) -> String) {
        ui.collapsing("Многодневные планы Desktop", |ui| {
            ui.weak(
                "Просмотр сохранённого графика. Rust Lab не запускает сеансы и не изменяет файл.",
            );
            ui.horizontal_wrapped(|ui| {
                if ui.button("Путь Desktop 1.0.60").clicked() {
                    self.path = droidhub_core::paths::desktop_import_dir()
                        .join("google_warmup_plans.json")
                        .to_string_lossy()
                        .into_owned();
                    self.result = None;
                }
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut self.path)
                            .desired_width(300.)
                            .hint_text("Полный путь к google_warmup_plans.json"),
                    )
                    .changed()
                {
                    self.result = None;
                }
                if ui
                    .add_enabled(!self.path.trim().is_empty(), egui::Button::new("Прочитать"))
                    .clicked()
                {
                    self.result = Some(read(Path::new(self.path.trim())));
                }
                if ui.button("Очистить просмотр").clicked() {
                    *self = Self::default();
                }
            });
            match &self.result {
                None => {}
                Some(Err(msg)) => {
                    ui.colored_label(crate::chrome::colors().error, *msg);
                }
                Some(Ok(rows)) if rows.is_empty() => {
                    ui.weak("Незавершённых планов нет");
                }
                Some(Ok(rows)) => {
                    let today = Local::now().date_naive();
                    egui::ScrollArea::both()
                        .id_salt("saved-plans")
                        .max_height(185.)
                        .show(ui, |ui| {
                            egui::Grid::new("plan-days").striped(true).show(ui, |ui| {
                                for title in [
                                    "Телефон",
                                    "Состояние",
                                    "Прогресс",
                                    "Последний сеанс",
                                    "Следующий сеанс по плану",
                                    "Календарь",
                                ] {
                                    ui.strong(title);
                                }
                                ui.end_row();
                                for row in rows {
                                    let name = alias(&row.device);
                                    ui.label(if name.is_empty() { &row.device } else { &name });
                                    ui.label(row.state(today));
                                    ui.label(format!("{} из {} дней", row.completed, row.days));
                                    ui.label(
                                        row.last_at
                                            .map(|t| t.format("%d.%m.%Y %H:%M").to_string())
                                            .or_else(|| {
                                                row.last.map(|d| d.format("%d.%m.%Y").to_string())
                                            })
                                            .unwrap_or_else(|| "—".into()),
                                    );
                                    ui.label(row.next.map_or_else(
                                        || "—".into(),
                                        |t| t.format("%d.%m.%Y %H:%M").to_string(),
                                    ));
                                    if row.sessions.is_empty() {
                                        ui.weak("—");
                                    } else {
                                        ui.menu_button(
                                            format!("Сеансы ({})", row.sessions.len()),
                                            |ui| {
                                                egui::ScrollArea::vertical().max_height(240.).show(
                                                    ui,
                                                    |ui| {
                                                        for (day, date) in &row.sessions {
                                                            ui.label(format!(
                                                                "День {day} · {}",
                                                                date.format("%d.%m.%Y")
                                                            ));
                                                        }
                                                    },
                                                );
                                            },
                                        );
                                    }
                                    ui.end_row();
                                }
                            });
                        });
                }
            }
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_unfinished_plans_without_account_or_private_fields() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("google_warmup_plans.json");
        let raw=br#"{"private-id":{"device_id":"USB1","password":"private-value","completed_days":2,"target_days":4,"last_session_date":"2026-12-15","next_session_at":"2026-12-16T12:30:00Z"},"done":{"status":"completed"},"stop":{"status":"cancelled"},"full":{"device_id":"USB2","completed_days":3,"target_days":3}}"#;
        std::fs::write(&file, raw).unwrap();
        let mut rows = read(&file).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(!format!("{rows:?}").contains("private"));
        let date = "2026-12-15".parse().unwrap();
        assert_eq!(rows[0].state(date), "Пауза до следующего дня");
        assert_eq!(rows[0].state(date.succ_opt().unwrap()), "Ожидает запуска");
        assert!(rows[0].next.is_some());
        rows[0].paused = true;
        assert_eq!(rows[0].state(date), "План на паузе");
        assert_eq!(std::fs::read(file).unwrap(), raw);
    }
    #[test]
    fn calendar_uses_dates_only_and_suppresses_paused_or_manual_next_session() {
        for flag in [
            serde_json::json!({"paused":true}),
            serde_json::json!({"auto_continue":false}),
        ] {
            let mut plan = serde_json::json!({"device_id":"USB","completed_days":2,"target_days":4,
            "last_session_at":"2026-12-15T12:30:00Z","next_session_at":"2026-12-16T12:30:00Z",
            "history":[{"day":1,"date":"2026-12-14","phase":"private"},{"day":2,"date":"2026-12-15"},{"day":3,"date":"2026-12-16"},{"day":1,"date":"private"}]});
            plan.as_object_mut()
                .unwrap()
                .extend(flag.as_object().unwrap().clone());
            let rows = parse(serde_json::json!({"private":plan}).to_string().as_bytes()).unwrap();
            let row = &rows[0];
            assert!(row.next.is_none() && row.last_at.is_some());
            assert_eq!(
                row.sessions,
                vec![
                    (2, "2026-12-15".parse().unwrap()),
                    (1, "2026-12-14".parse().unwrap())
                ]
            );
            assert!(!format!("{row:?}").contains("private"));
        }
    }
    #[test]
    fn invalid_plan_never_displays_partial_or_raw_data() {
        for value in ["true", "-1", "1.2", "null", "0"] {
            let text = format!(
                r#"{{"ok":{{"device_id":"USB","completed_days":0,"target_days":4}},"private":{{"device_id":"A","completed_days":0,"target_days":{value}}}}}"#
            );
            assert_eq!(parse(text.as_bytes()), Err(INVALID));
        }
        assert!(read(Path::new("relative.json")).is_err());
    }
}
