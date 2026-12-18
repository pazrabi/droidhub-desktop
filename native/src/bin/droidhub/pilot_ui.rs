use droidhub_core::pilot;
use eframe::egui;
use serde_json::Value;
use std::{io, path::PathBuf, sync::mpsc};

#[derive(Default)]
pub(super) struct Panel {
    simulate: bool,
    devices: usize,
    events: String,
    snapshot: String,
    output: String,
    pending: Option<mpsc::Receiver<io::Result<Value>>>,
    result: Option<Value>,
    error: String,
}
impl Panel {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.collapsing("Длительный прогон и сверка журнала", |ui| self.content(ui));
    }
    fn content(&mut self, ui: &mut egui::Ui) {
        if let Some(rx) = &self.pending {
            match rx.try_recv(){
                Ok(Ok(v))=>self.result=Some(v),
                Err(mpsc::TryRecvError::Empty)=>{ui.spinner();ui.label("Идёт проверка. Дождитесь окончания перед закрытием программы.");return}
                Ok(Err(e)) if e.kind()==io::ErrorKind::AlreadyExists=>self.error="Укажите новую папку. Существующая папка не изменена.".into(),
                _=>self.error="Проверка прервана. Проверьте формат журнала, доступ к файлам и отсутствие несохранённых изменений SQLite.".into()
            }
            self.pending = None;
        }
        let previous = self.simulate;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.simulate, false, "Проверить файлы");
            ui.selectable_value(&mut self.simulate, true, "Имитация без телефонов");
        });
        let mut changed = previous != self.simulate;
        if self.simulate {
            ui.label("8 виртуальных часов, 110 запусков и 22 переподключения. Показания памяти и USB смоделированы. Связи с телефонами нет.");
            if self.devices == 0 {
                self.devices = 2
            }
            ui.horizontal(|ui| {
                ui.label("Телефонов");
                for n in [1, 2, 20] {
                    changed |= ui
                        .selectable_value(&mut self.devices, n, n.to_string())
                        .changed();
                }
            });
            ui.label("Полный путь к новой папке результатов");
            changed |= ui.text_edit_singleline(&mut self.output).changed();
        } else {
            ui.label("Журнал событий длительного прогона JSONL");
            changed |= ui.text_edit_singleline(&mut self.events).changed();
            ui.label("Закрытая копия SQLite только с запусками usb_diagnostics · необязательно");
            changed |= ui.text_edit_singleline(&mut self.snapshot).changed();
        }
        if changed {
            self.result = None;
            self.error.clear();
        }
        let sim = self.simulate;
        let path = PathBuf::from(if sim {
            self.output.trim()
        } else {
            self.events.trim()
        });
        let db = PathBuf::from(self.snapshot.trim());
        let audit = !sim && !db.as_os_str().is_empty();
        let valid = path.is_absolute() && (!audit || db.is_absolute());
        if ui
            .add_enabled(
                valid,
                egui::Button::new(if sim {
                    "Запустить имитацию"
                } else {
                    "Проверить журнал"
                }),
            )
            .clicked()
        {
            self.error.clear();
            self.result = None;
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            let ctx = ui.ctx().clone();
            let n = self.devices;
            std::thread::spawn(move || {
                let result = (|| {
                    if sim {
                        return pilot::rehearse(&path, n);
                    }
                    let mut data = serde_json::json!({"soak_report":pilot::report(&path,600.)?});
                    if audit {
                        data["sqlite_audit"] = pilot::audit(&path, &db)?;
                    }
                    Ok(data)
                })();
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        }
        if !self.error.is_empty() {
            ui.colored_label(crate::chrome::colors().error, &self.error);
        }
        let Some(v) = &self.result else { return };
        let r = &v["soak_report"];
        if r["synthetic"] == true {
            ui.colored_label(
                crate::chrome::colors().warning,
                "Имитация · не подтверждает работу оборудования",
            );
        }
        ui.strong(match r["status"].as_str() {
            Some("pass") => "Условия длительного прогона выполнены",
            Some("fail") => "Обнаружены сбои или превышение порога памяти",
            _ => "Недостаточно данных",
        });
        let runs = &r["runs"];
        ui.label(format!(
            "{:.2} ч · циклов USB {} · запусков {}",
            r["duration"]["duration_hours"].as_f64().unwrap_or_default(),
            r["cycles"]["full_cycles"],
            runs["total_runs"]
        ));
        ui.label(format!(
            "Успешно {} · частично {} · ошибок {} · отменено {}",
            runs["succeeded_runs"],
            runs["partial_runs"],
            runs["failed_runs"],
            runs["cancelled_runs"]
        ));
        if let Some(p) = r["rss"]["growth_pct"].as_f64() {
            ui.label(format!("Рост памяти после первых 10 минут · {p:.2} %"));
        }
        for issue in r["reasons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            ui.label(issue);
        }
        let check = &v["sqlite_audit"];
        if !check.is_null() {
            ui.strong(match check["status"].as_str() {
                Some("match") if check["comparison"] == "run_sha256" => {
                    "SQLite · все запуски и статусы совпали"
                }
                Some("match") => "SQLite · количество запусков по статусам совпало",
                Some("incomplete") => "SQLite · обнаружены незавершённые данные",
                _ => "SQLite · есть расхождения",
            });
            ui.label(format!(
                "Запусков в журнале {} · в базе {}",
                check["counts"]["events"]["total"], check["counts"]["snapshot"]["total"]
            ));
            if let Some(detail) = check["limitation"].as_str() {
                ui.weak(detail);
            }
            for issue in check["differences"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                ui.label(issue);
            }
        } else {
            ui.weak("Сверка с SQLite не выполнялась.");
        }
        if ui.button("Копировать отчёт JSON").clicked() {
            ui.ctx().copy_text(v.to_string());
        }
    }
}
