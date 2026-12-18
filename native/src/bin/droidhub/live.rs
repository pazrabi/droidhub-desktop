use eframe::egui;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const DURATIONS: [(u64, &str); 4] = [(10, "10 с"), (60, "60 с"), (3600, "1 ч"), (28800, "8 ч")];
const MAX_TARGETS: usize = 20;
const MAX_RUNS: u32 = 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    path: String,
    duration: u64,
    runs: u32,
    demo: bool,
    targets: BTreeMap<String, String>,
}

impl Request {
    fn validate(&self) -> Result<(), &'static str> {
        if self.path.trim().is_empty() || !Path::new(&self.path).is_absolute() {
            return Err("Укажите полный путь к новой папке");
        }
        if Path::new(&self.path).exists() {
            return Err("Папка уже существует. Укажите путь к новой папке");
        }
        if !DURATIONS
            .iter()
            .any(|(seconds, _)| *seconds == self.duration)
        {
            return Err("Выберите длительность: 10 с, 60 с, 1 ч или 8 ч");
        }
        if self.demo {
            if self.runs != 0 {
                return Err("Для демо-режима число запусков должно быть 0");
            }
            if !self.targets.is_empty() {
                return Err("Для демо-режима список устройств должен быть пуст");
            }
        } else {
            if !(1..=MAX_TARGETS).contains(&self.targets.len()) {
                return Err("Для USB выберите от 1 до 20 устройств");
            }
            if self
                .targets
                .iter()
                .any(|(serial, transport)| serial.trim().is_empty() || transport.trim().is_empty())
            {
                return Err("Выбранное устройство без номера или транспорта");
            }
            let max = self.duration.min(u64::from(MAX_RUNS)) as u32;
            if self.runs == 0 || self.runs > max {
                return Err("Число запусков вне допустимого диапазона");
            }
        }
        Ok(())
    }
}

struct Done {
    report: Value,
    path: String,
}

#[derive(Default)]
pub(super) struct Live {
    path: String,
    duration: u64,
    runs: u32,
    usb: bool,
    confirmed: Option<Request>,
    pending: Option<mpsc::Receiver<Result<Done, String>>>,
    started: Option<Instant>,
    last_selected: Option<BTreeMap<String, String>>,
    last_allowed: Option<bool>,
    result: Option<Done>,
    error: String,
}

impl Live {
    pub(super) fn show(
        &mut self,
        ui: &mut eframe::egui::Ui,
        selected: &std::collections::BTreeMap<String, String>,
        allowed: bool,
    ) {
        self.poll();
        if !DURATIONS
            .iter()
            .any(|(seconds, _)| *seconds == self.duration)
        {
            self.duration = 60;
        }
        self.sync_context(selected, allowed);
        let usb_eligible = allowed && (1..=MAX_TARGETS).contains(&selected.len());
        if self.usb && !usb_eligible {
            self.usb = false;
            self.reset_confirmation();
        }
        ui.collapsing(
            "Записать работу отдельного окна",
            |ui| {
                self.content(ui, selected, allowed);
            },
        );
    }

    fn content(&mut self, ui: &mut egui::Ui, selected: &BTreeMap<String, String>, allowed: bool) {
        let running = self.pending.is_some();
        let usb_eligible = allowed && (1..=MAX_TARGETS).contains(&selected.len());

        ui.label("Откроется отдельное окно. Оно закроется по таймеру. Чтобы прервать запись, закройте его вручную.");
        ui.label("Демо-режим работает без ADB. По USB проверяются версия Android и батарея. Снимки экрана не сохраняются. Серийные номера остаются в базе SQLite.");
        if let Some(done) = &self.result {
            show_report(ui, done);
            if ui.button("Новая запись").clicked() {
                self.result = None;
                self.path.clear();
            }
            return;
        }

        if running {
            let elapsed = self.started.map_or(Duration::ZERO, |t| t.elapsed());
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "Идёт запись отдельного окна · прошло {}",
                    elapsed_text(elapsed)
                ));
            });
            ui.weak("Повторный запуск недоступен до завершения текущей записи. Закройте отдельное окно, чтобы прервать запись.");
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            return;
        }

        ui.separator();

        let mut path = self.path.clone();
        let mut duration = self.duration;
        let mut usb = self.usb;
        let mut runs = self.runs;

        ui.label("Полный путь к новой папке результатов");
        ui.add(
            egui::TextEdit::singleline(&mut path)
                .desired_width(460.0)
                .hint_text("/полный/путь/к/новой/папке"),
        );

        ui.horizontal_wrapped(|ui| {
            ui.label("Длительность");
            for (seconds, label) in DURATIONS {
                ui.selectable_value(&mut duration, seconds, label);
            }
        });

        ui.horizontal_wrapped(|ui| {
            ui.label("Режим");
            ui.selectable_value(&mut usb, false, "Демо без ADB");
            ui.add_enabled_ui(usb_eligible, |ui| {
                ui.selectable_value(&mut usb, true, "USB · выбранные устройства");
            });
        });
        if !usb_eligible {
            ui.weak("USB-режим доступен только без демо/фонового монитора и при выборе от 1 до 20 устройств.");
        }

        if usb {
            let max_runs = duration.min(u64::from(MAX_RUNS)).max(1) as u32;
            if runs == 0 {
                runs = 1;
            }
            if runs > max_runs {
                runs = max_runs;
            }
            ui.horizontal_wrapped(|ui| {
                ui.label("Число запусков");
                ui.add(egui::DragValue::new(&mut runs).range(1..=max_runs));
                ui.weak(format!("от 1 до {max_runs}"));
            });
            if let Some(first) = selected.keys().next() {
                ui.label(format!(
                    "Для событий отключения используется первый по алфавиту номер: {first}"
                ));
            }
        } else {
            ui.label("Число запусков: 0 · демо без запусков на устройствах");
        }

        self.update_form(path, duration, usb, runs);

        let request = self.snapshot_request(selected);
        let validation: Result<(), &'static str> = if self.usb && !allowed {
            Err("USB-режим доступен только без демо/фонового монитора")
        } else if self.usb && !(1..=MAX_TARGETS).contains(&selected.len()) {
            Err("Для USB выберите от 1 до 20 устройств")
        } else {
            request.validate()
        };

        if self.path.trim().is_empty() {
            ui.weak("Укажите полный абсолютный путь к новой папке.");
        } else if let Err(message) = validation {
            ui.colored_label(crate::chrome::colors().error, message);
        }

        let stale = self
            .confirmed
            .as_ref()
            .is_some_and(|prepared| *prepared != request || (!prepared.demo && !allowed));
        if stale {
            self.confirmed = None;
        }

        let can_prepare = !running && validation.is_ok();
        let can_start = !running && validation.is_ok() && self.confirmed.is_some();
        let mut prepare_clicked = false;
        let mut start_clicked = false;
        ui.horizontal_wrapped(|ui| {
            prepare_clicked = ui
                .add_enabled(can_prepare, egui::Button::new("Подготовить"))
                .clicked();
            start_clicked = ui
                .add_enabled(can_start, egui::Button::new("Начать"))
                .clicked();
        });

        if prepare_clicked {
            self.error.clear();
            if let Err(message) = self.prepare(selected, allowed) {
                self.error = message.to_string();
            }
        }
        if start_clicked {
            self.error.clear();
            match self.take_confirmed(selected, allowed) {
                Ok(request) => self.spawn(ui.ctx(), request),
                Err(message) => self.error = message.to_string(),
            }
        }

        if let Some(prepared) = &self.confirmed {
            let mode = if prepared.demo {
                "демо без ADB"
            } else {
                "USB"
            };
            let targets = if prepared.demo {
                "без телефонов".to_string()
            } else {
                format!(
                    "телефоны · {}",
                    prepared
                        .targets
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            ui.label(format!(
                "Подготовлено: {mode} · {} с · запусков {} · {targets}",
                prepared.duration, prepared.runs
            ));
            ui.weak("Проверьте параметры и нажмите «Начать». Изменение полей, выбора или доступности USB сбросит подготовку.");
        }

        if !self.error.is_empty() {
            ui.colored_label(crate::chrome::colors().error, &self.error);
        }
    }

    fn poll(&mut self) {
        let event = match &self.pending {
            Some(rx) => rx.try_recv(),
            None => return,
        };
        match event {
            Ok(result) => {
                self.pending = None;
                self.started = None;
                match result {
                    Ok(done) => {
                        self.error.clear();
                        self.result = Some(done);
                    }
                    Err(message) => self.error = message,
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                self.started = None;
                self.error = "Запуск записи прерван без отчёта".into();
            }
        }
    }

    fn sync_context(&mut self, selected: &BTreeMap<String, String>, allowed: bool) -> bool {
        let selection_changed = self
            .last_selected
            .as_ref()
            .is_some_and(|previous| previous != selected);
        let allowed_changed = self
            .last_allowed
            .is_some_and(|previous| previous != allowed);
        let reset = selection_changed || (allowed_changed && self.usb);
        self.last_selected = Some(selected.clone());
        self.last_allowed = Some(allowed);
        if reset {
            self.reset_confirmation();
        }
        reset
    }

    fn update_form(&mut self, path: String, duration: u64, usb: bool, runs: u32) -> bool {
        let changed =
            path != self.path || duration != self.duration || usb != self.usb || runs != self.runs;
        self.path = path;
        self.duration = duration;
        self.usb = usb;
        self.runs = runs;
        if changed {
            self.reset_confirmation();
        }
        changed
    }

    fn reset_confirmation(&mut self) {
        self.confirmed = None;
        self.error.clear();
    }

    fn snapshot_request(&self, selected: &BTreeMap<String, String>) -> Request {
        Request {
            path: self.path.trim().to_string(),
            duration: self.duration,
            runs: if self.usb { self.runs } else { 0 },
            demo: !self.usb,
            targets: if self.usb {
                selected.clone()
            } else {
                BTreeMap::new()
            },
        }
    }

    fn prepare(
        &mut self,
        selected: &BTreeMap<String, String>,
        allowed: bool,
    ) -> Result<Request, &'static str> {
        if self.pending.is_some() {
            return Err("Запись уже идёт");
        }
        if self.usb && !allowed {
            return Err("USB-режим доступен только без демо/фонового монитора");
        }
        if self.usb && !(1..=MAX_TARGETS).contains(&selected.len()) {
            return Err("Для USB выберите от 1 до 20 устройств");
        }
        let request = self.snapshot_request(selected);
        request.validate()?;
        self.confirmed = Some(request.clone());
        Ok(request)
    }

    fn take_confirmed(
        &mut self,
        selected: &BTreeMap<String, String>,
        allowed: bool,
    ) -> Result<Request, &'static str> {
        if self.pending.is_some() {
            return Err("Запись уже идёт");
        }
        let Some(request) = self.confirmed.clone() else {
            return Err("Сначала нажмите «Подготовить»");
        };
        if request != self.snapshot_request(selected) {
            self.confirmed = None;
            return Err("Параметры изменились. Нажмите «Подготовить» заново.");
        }
        if !request.demo && !allowed {
            self.confirmed = None;
            return Err("USB-режим недоступен. Нажмите «Подготовить» заново.");
        }
        if let Err(message) = request.validate() {
            self.confirmed = None;
            return Err(message);
        }
        self.confirmed = None;
        Ok(request)
    }

    fn spawn(&mut self, ctx: &egui::Context, request: Request) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.started = Some(Instant::now());
        self.result = None;
        self.error.clear();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let result = run_core(&request);
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }
}

fn run_core(request: &Request) -> Result<Done, String> {
    let exe =
        std::env::current_exe().map_err(|_| "Не удалось определить путь к DroidHub".to_string())?;
    let core = exe.with_file_name(format!("droidhub-core{}", std::env::consts::EXE_SUFFIX));
    let mut command = Command::new(core);
    super::tools::local(&mut command);
    command
        .arg("--record-selected")
        .arg(&request.path)
        .arg(request.duration.to_string())
        .arg(request.runs.to_string());
    if request.demo {
        command.arg("--demo");
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = command
        .spawn()
        .map_err(|e| format!("Не удалось запустить droidhub-core: {e}"))?;

    let targets: Vec<(&String, &String)> = if request.demo {
        Vec::new()
    } else {
        request.targets.iter().collect()
    };
    let transfer_ok = match child.stdin.take() {
        Some(mut stdin) => {
            let ok = serde_json::to_writer(&mut stdin, &targets).is_ok() && stdin.flush().is_ok();
            drop(stdin);
            ok
        }
        None => false,
    };
    if !transfer_ok {
        let _ = child.kill();
        let _ = child.wait();
        return Err("Не удалось передать список выбранных устройств в droidhub-core".into());
    }

    let output = child
        .wait_with_output()
        .map_err(|_| "Не удалось дождаться завершения droidhub-core".to_string())?;
    let report: Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "droidhub-core не вернул корректный отчёт JSON".to_string())?;
    Ok(Done {
        report,
        path: request.path.clone(),
    })
}

fn value_text(value: &Value) -> String {
    match value {
        Value::Null => "—".into(),
        Value::Bool(true) => "Да".into(),
        Value::Bool(false) => "Нет".into(),
        Value::String(text) => match text.as_str() {
            "pass" => "Пороги достигнуты",
            "fail" => "Обнаружены проблемы",
            "incomplete" => "Недостаточно данных",
            _ => "—",
        }
        .into(),
        other => other.to_string(),
    }
}

fn elapsed_text(elapsed: Duration) -> String {
    let total = elapsed.as_secs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours} ч {minutes:02} мин {seconds:02} с")
    } else if minutes > 0 {
        format!("{minutes} мин {seconds:02} с")
    } else {
        format!("{seconds} с")
    }
}

fn show_report(ui: &mut egui::Ui, done: &Done) {
    let report = &done.report;
    let (title, color) = match report["recording_ok"].as_bool() {
        Some(true) => ("Запись завершена успешно", crate::chrome::colors().good),
        Some(false) => (
            "Запись завершена с замечаниями",
            crate::chrome::colors().warning,
        ),
        None => ("Отчёт о записи", crate::chrome::colors().muted),
    };
    ui.colored_label(color, title);
    if report["synthetic"] == true {
        ui.weak("Демозапись без телефонов. Для приёмки нужен реальный стенд.");
    }
    if let Some(seconds) = report["duration_sec"].as_f64() {
        ui.label(format!("Длительность · {:.1} с", seconds));
    }
    let fields = [
        ("Замеров памяти", &report["rss_samples"]),
        ("Досрочный выход", &report["early_exit"]),
        ("Аварийных завершений", &report["crashes"]),
        ("Осталось дочерних процессов", &report["remaining_children"]),
        ("Потеряно запусков", &report["lost_runs"]),
        ("Начато проверок", &report["runs_started"]),
        ("Пропусков опроса USB", &report["usb_poll_gaps"]),
        ("Длительное испытание", &report["soak_report"]["status"]),
    ];
    for (name, value) in fields {
        ui.label(format!("{name} · {}", value_text(value)));
    }
    ui.monospace(&done.path);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_path(dir: &tempfile::TempDir, name: &str) -> String {
        dir.path().join(name).to_string_lossy().into_owned()
    }

    fn selected(names: &[&str]) -> BTreeMap<String, String> {
        names
            .iter()
            .map(|name| ((*name).to_owned(), format!("transport-{name}")))
            .collect()
    }

    fn usb_request(dir: &tempfile::TempDir, name: &str) -> Request {
        Request {
            path: new_path(dir, name),
            duration: 10,
            runs: 5,
            demo: false,
            targets: selected(&["AAA"]),
        }
    }

    #[test]
    fn validates_demo_request() {
        let dir = tempfile::tempdir().unwrap();
        let request = Request {
            path: new_path(&dir, "demo"),
            duration: 60,
            runs: 0,
            demo: true,
            targets: BTreeMap::new(),
        };
        assert_eq!(request.validate(), Ok(()));

        let mut wrong_runs = request.clone();
        wrong_runs.runs = 1;
        assert!(wrong_runs.validate().is_err());

        let mut wrong_targets = request;
        wrong_targets.targets = selected(&["AAA"]);
        assert!(wrong_targets.validate().is_err());
    }

    #[test]
    fn validates_usb_request_and_runs_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let mut request = usb_request(&dir, "usb");
        assert_eq!(request.validate(), Ok(()));

        for (duration, runs, valid) in [
            (10, 10, true),
            (10, 11, false),
            (60, 60, true),
            (60, 61, false),
            (3600, 1000, true),
            (3600, 1001, false),
            (28800, 1000, true),
            (28800, 1001, false),
            (28800, 0, false),
            (11, 1, false),
        ] {
            request.duration = duration;
            request.runs = runs;
            assert_eq!(request.validate().is_ok(), valid, "{duration}/{runs}");
        }
    }

    #[test]
    fn validates_target_count_and_contents() {
        let dir = tempfile::tempdir().unwrap();
        let mut request = usb_request(&dir, "targets");
        request.duration = 60;
        request.runs = 1;

        request.targets.clear();
        assert!(request.validate().is_err());

        request.targets = (0..20)
            .map(|index| (format!("S{index:02}"), format!("T{index:02}")))
            .collect();
        assert_eq!(request.validate(), Ok(()));

        request.targets.insert("S20".into(), "T20".into());
        assert!(request.validate().is_err());

        let mut blank = usb_request(&dir, "blank");
        blank.targets = BTreeMap::from([(String::new(), "T".into())]);
        assert!(blank.validate().is_err());
    }

    #[test]
    fn validates_full_new_folder_path() {
        let dir = tempfile::tempdir().unwrap();
        let request = Request {
            path: "relative/folder".into(),
            duration: 60,
            runs: 0,
            demo: true,
            targets: BTreeMap::new(),
        };
        assert!(request.validate().is_err());

        let existing = Request {
            path: dir.path().to_string_lossy().into_owned(),
            ..request.clone()
        };
        assert!(existing.validate().is_err());

        let fresh = Request {
            path: new_path(&dir, "fresh"),
            ..request
        };
        assert_eq!(fresh.validate(), Ok(()));
    }

    #[test]
    fn snapshot_is_demo_zero_or_exact_usb_targets() {
        let dir = tempfile::tempdir().unwrap();
        let chosen = selected(&["BBB", "AAA"]);
        let plain = new_path(&dir, "snapshot");
        let mut live = Live {
            path: format!("  {plain}  "),
            duration: 60,
            runs: 7,
            usb: false,
            ..Live::default()
        };

        let demo = live.snapshot_request(&chosen);
        assert!(demo.demo);
        assert_eq!(demo.runs, 0);
        assert!(demo.targets.is_empty());
        assert_eq!(demo.path, plain);

        live.usb = true;
        let usb = live.snapshot_request(&chosen);
        assert!(!usb.demo);
        assert_eq!(usb.runs, 7);
        assert_eq!(usb.targets, chosen);
    }

    #[test]
    fn changing_any_form_field_resets_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let chosen = selected(&["AAA", "BBB"]);
        let mut live = Live {
            path: new_path(&dir, "form"),
            duration: 60,
            runs: 5,
            usb: true,
            ..Live::default()
        };
        live.sync_context(&chosen, true);
        live.prepare(&chosen, true).unwrap();

        let original = (live.path.clone(), live.duration, live.usb, live.runs);
        for (path, duration, usb, runs) in [
            (new_path(&dir, "other"), original.1, original.2, original.3),
            (original.0.clone(), 3600, original.2, original.3),
            (original.0.clone(), original.1, false, original.3),
            (original.0.clone(), original.1, original.2, 6),
        ] {
            live.update_form(original.0.clone(), original.1, original.2, original.3);
            live.sync_context(&chosen, true);
            live.prepare(&chosen, true).unwrap();
            assert!(live.confirmed.is_some());
            assert!(live.update_form(path, duration, usb, runs));
            assert!(live.confirmed.is_none());
        }
    }

    #[test]
    fn context_changes_reset_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let chosen = selected(&["AAA", "BBB"]);
        let other = selected(&["AAA", "CCC"]);
        let path = new_path(&dir, "context");

        let setup = |usb: bool| {
            let mut live = Live {
                path: path.clone(),
                duration: 60,
                runs: 5,
                usb,
                ..Live::default()
            };
            live.sync_context(&chosen, true);
            live.prepare(&chosen, true).unwrap();
            live
        };

        let mut live = setup(true);
        assert!(!live.sync_context(&chosen, true));
        assert!(live.confirmed.is_some());
        assert!(live.sync_context(&other, true));
        assert!(live.confirmed.is_none());

        let mut live = setup(true);
        assert!(live.sync_context(&chosen, false));
        assert!(live.confirmed.is_none());

        let mut live = setup(false);
        assert!(!live.sync_context(&chosen, false));
        assert!(live.confirmed.is_some());

        let mut live = setup(true);
        let request = live.take_confirmed(&chosen, true).unwrap();
        assert!(!request.demo);
        assert!(live.confirmed.is_none());
        assert!(live.take_confirmed(&chosen, true).is_err());
    }
}
