use droidhub_core::hotplug::{self, Recorder};
use eframe::egui;
use serde_json::Value;
use std::{io, path::PathBuf, sync::mpsc};
#[derive(Default)]
pub struct Panel {
    path: String,
    recording: Option<Recorder>,
    cycle: u64,
    marked: [[bool; 3]; 2],
    pending: Option<mpsc::Receiver<io::Result<Value>>>,
    error: String,
    result: Option<Value>,
}
fn verdict(v: &Value) -> &'static str {
    match v.as_str() {
        Some("PASSED") => "Норма",
        Some("FAILED") => "Превышено время",
        _ => "Мало данных",
    }
}
impl Panel {
    fn load(&mut self, ctx: egui::Context, path: PathBuf) {
        self.error.clear();
        self.result = None;
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(hotplug::report(&path));
            ctx.request_repaint();
        });
    }
    pub fn show(&mut self, ui: &mut egui::Ui, allowed: bool) {
        ui.collapsing("Замер переподключения USB", |ui| {
            self.content(ui, allowed)
        });
    }
    fn content(&mut self, ui: &mut egui::Ui, allowed: bool) {
        ui.label("Ручные отметки времени. Для каждого перехода отметьте физическое событие, затем изменение в ADB и в Парке в порядке наблюдения.");
        ui.label("Цель — не более 4 с до обновления Парка в 95% случаев. Нужно по 30 полных замеров каждого перехода.");
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(Ok(v)) => self.result = Some(v),
                Ok(Err(e)) if e.kind() == io::ErrorKind::InvalidData => {
                    self.error = "Некорректный формат журнала JSONL".into()
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ui.spinner();
                    return;
                }
                _ => self.error = "Не удалось прочитать журнал".into(),
            }
            self.pending = None;
        }
        let busy = self.recording.is_some();
        if ui
            .add_enabled(
                !busy,
                egui::TextEdit::singleline(&mut self.path)
                    .desired_width(f32::INFINITY)
                    .hint_text("Полный путь к файлу .jsonl"),
            )
            .changed()
        {
            self.error.clear();
            self.result = None;
        }
        let path = PathBuf::from(self.path.trim());
        let valid = path.is_absolute()
            && path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("jsonl"));
        if !busy {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        valid && allowed,
                        egui::Button::new("Начать запись в новый файл"),
                    )
                    .clicked()
                {
                    self.error.clear();
                    self.result = None;
                    match Recorder::create(&path) {
                        Ok(log) => {
                            self.recording = Some(log);
                            self.cycle = 1;
                            self.marked = Default::default();
                        }
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                            self.error = "Файл существует. Выберите новое имя.".into()
                        }
                        Err(_) => self.error = "Не удалось создать журнал".into(),
                    }
                }
                if ui
                    .add_enabled(valid, egui::Button::new("Открыть отчёт"))
                    .clicked()
                {
                    self.load(ui.ctx().clone(), path.clone());
                }
                if ui.button("Показать пример").clicked() {
                    self.error.clear();
                    self.result = hotplug::demo_report().ok();
                }
            });
        }
        if let Some(log) = &mut self.recording {
            ui.strong(format!("Идёт запись · цикл {}", self.cycle));
            let mut failed = false;
            egui::Grid::new("hotplug-marks").show(ui, |ui| {
                for (i, (edge, title)) in
                    [("disconnect", "Отключение"), ("reconnect", "Подключение")]
                        .into_iter()
                        .enumerate()
                {
                    ui.label(title);
                    for (j, (kind, label)) in
                        [("marker", "Событие"), ("adb", "ADB"), ("park", "Парк")]
                            .into_iter()
                            .enumerate()
                    {
                        let done = self.marked[i][j];
                        let button = if done {
                            format!("✓ {label}")
                        } else {
                            label.to_owned()
                        };
                        if ui
                            .add_enabled(
                                !done && (j == 0 || self.marked[i][0]),
                                egui::Button::new(button),
                            )
                            .clicked()
                        {
                            if log.mark(self.cycle, edge, kind).is_ok() {
                                self.marked[i][j] = true;
                            } else {
                                failed = true;
                            }
                        }
                    }
                    ui.end_row();
                }
            });
            if failed {
                self.recording = None;
                self.error = "Ошибка записи. Проверьте доступ к файлу и свободное место.".into();
            } else {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            self.marked.iter().flatten().any(|b| *b),
                            egui::Button::new("Следующий цикл"),
                        )
                        .clicked()
                    {
                        self.cycle += 1;
                        self.marked = Default::default();
                    }
                    if ui.button("Завершить и показать отчёт").clicked() {
                        self.recording = None;
                        self.load(ui.ctx().clone(), path);
                    }
                });
            }
        }
        if !self.error.is_empty() {
            ui.colored_label(crate::chrome::colors().error, &self.error);
        }
        if let Some(v) = &self.result {
            if v["demo"] == true {
                ui.strong("Пример · 30 синтетических циклов, без измерений на телефонах");
            }
            ui.strong(verdict(&v["status"]));
            for (key, label) in [("disconnect", "Отключение"), ("reconnect", "Подключение")]
            {
                let edge = &v["transitions"][key];
                let p95 = edge["p95_marker_to_park_sec"]
                    .as_f64()
                    .map_or_else(|| "—".into(), |t| format!("{t:.3} с"));
                ui.label(format!(
                    "{label} · {} · полных замеров {} из {} · p95 {p95}",
                    verdict(&edge["status"]),
                    edge["valid_count"],
                    edge["total_cycles_seen"]
                ));
            }
            let a = &v["summary"]["anomalies_total"];
            ui.label(format!(
                "Неполных замеров {} · повторов {} · наблюдений до события {}",
                a["incomplete_sets"], a["duplicates"], a["observations_before_marker"]
            ));
        }
    }
}
