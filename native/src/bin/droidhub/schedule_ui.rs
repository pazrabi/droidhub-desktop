//! Панель управления локальными расписаниями диагностики из GUI.

use droidhub_core::{schedule, schedule_service as service, scheduler};
use eframe::egui::{self, Color32, RichText};
use serde_json::Value;
use std::{fs::File, io::Read, path::Path, time::Duration};

const TITLE: &str = "Диагностика по расписанию";
const MAX_BYTES: usize = 65_536;
const READ_LIMIT: usize = MAX_BYTES + 1;
const PATH_ERROR: &str = "Укажите полный путь к существующему файлу конфигурации.";
const CHANGED_ERROR: &str = "Файл изменился после проверки. Проверьте конфигурацию снова.";

struct Verified {
    path: String,
    raw: Vec<u8>,
    source: Value,
    config: schedule::Config,
}
impl Verified {
    fn unchanged(&self, path: &str) -> bool {
        self.path == path && read_limited(path).is_ok_and(|current| current == self.raw)
    }
}

pub(super) struct Activity {
    pub cells: [String; 4],
    pub note: String,
    pub local: Option<(String, String, String)>,
}
impl Activity {
    pub fn selection_key(&self) -> &str {
        self.fingerprint().unwrap_or(&self.cells[0])
    }
    pub fn fingerprint(&self) -> Option<&str> {
        self.local.as_ref().map(|(key, _, _)| key.as_str())
    }
    pub fn matches(&self, key: &str, scenario: &str, devices: &[String]) -> bool {
        self.local.as_ref().is_some_and(|(id, kind, serial)| {
            id == key && kind == scenario && devices == std::slice::from_ref(serial)
        })
    }
}
#[derive(Default)]
pub(super) struct Panel {
    path: String,
    verified: Option<Verified>,
    error: Option<&'static str>,
    handle: Option<scheduler::Handle>,
    running: Option<schedule::Config>,
    stop_requested: bool,
    consent: bool,
    bg: Background,
}

fn read_limited(path: &str) -> Result<Vec<u8>, &'static str> {
    let file = Path::new(path);
    if path.is_empty()
        || !file.is_absolute()
        || !std::fs::metadata(file).is_ok_and(|meta| meta.is_file())
    {
        return Err(PATH_ERROR);
    }
    let file = File::open(file).map_err(|_| "Не удалось открыть файл конфигурации.")?;
    let mut raw = Vec::new();
    file.take(READ_LIMIT as u64)
        .read_to_end(&mut raw)
        .map_err(|_| "Не удалось прочитать файл конфигурации.")?;
    if raw.len() >= READ_LIMIT {
        return Err("Файл конфигурации больше 64 КБ.");
    }
    Ok(raw)
}
fn load_verified(path: &str) -> Result<Verified, &'static str> {
    let raw = read_limited(path)?;
    let config = schedule::parse_autonomy(&raw)?;
    let source =
        serde_json::from_slice(&raw).map_err(|_| "Конфигурация должна быть JSON-объектом.")?;
    Ok(Verified {
        path: path.to_owned(),
        raw,
        source,
        config,
    })
}
fn yes_no(value: bool) -> &'static str {
    if value {
        "да"
    } else {
        "нет"
    }
}
fn jobs_word(count: usize) -> &'static str {
    let (last, tail) = (count % 10, count % 100);
    if last == 1 && tail != 11 {
        "задание"
    } else if (2..=4).contains(&last) && !(12..=14).contains(&tail) {
        "задания"
    } else {
        "заданий"
    }
}
fn scenario_title(code: &str) -> &str {
    match code {
        "readiness" => "Проверка готовности",
        "usb_diagnostics" => "Диагностика USB",
        "phone_diagnostics" => "Диагностика телефона",
        "full_diagnostics" => "Диагностика телефона",
        "package_check" => "Проверка приложения",
        _ => code,
    }
}
fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(flag) => yes_no(*flag).to_owned(),
        _ => value.to_string(),
    }
}
fn params_text(params: &Value, scenario: &str) -> String {
    let mut parts = Vec::new();
    let mut has_check_frame = false;
    if let Some(map) = params.as_object() {
        for (key, value) in map {
            if key == "check_frame" {
                has_check_frame = true;
            }
            parts.push(format!("{key}: {}", value_text(value)));
        }
    }
    if scenario == "usb_diagnostics" && !has_check_frame {
        parts.push("check_frame: нет".into());
    }
    if parts.is_empty() {
        "нет".into()
    } else {
        parts.join(", ")
    }
}
fn source_for<'a>(source: &'a Value, job: &schedule::Job, index: usize) -> Option<&'a Value> {
    let rows = source.get("schedules")?.as_array()?;
    rows.iter()
        .find(|row| row.get("id").and_then(Value::as_str) == Some(job.id.as_str()))
        .or_else(|| rows.get(index))
}
fn timing_text(source: Option<&Value>) -> String {
    let Some(row) = source else {
        return "Время и окно: нет данных в исходном JSON.".into();
    };
    let mut parts = Vec::new();
    if let Some(times) = row.get("at").and_then(Value::as_array) {
        let times = times.iter().filter_map(Value::as_str).collect::<Vec<_>>();
        if !times.is_empty() {
            parts.push(format!("Время: {}", times.join(", ")));
        }
    }
    if let Some(seconds) = row.get("every_seconds").and_then(Value::as_u64) {
        parts.push(format!("Интервал: каждые {seconds} с"));
    }
    match row.get("window").and_then(Value::as_array) {
        Some(window) if window.len() == 2 => parts.push(format!(
            "Окно: {}–{}",
            window[0].as_str().unwrap_or("?"),
            window[1].as_str().unwrap_or("?")
        )),
        _ => parts.push("Окно: без ограничения".into()),
    }
    parts.join(" · ")
}
fn status_label(status: &str) -> (&'static str, Color32) {
    match status {
        "waiting" => ("Ожидает времени запуска", crate::chrome::colors().muted),
        "blocked" => ("Заблокировано", crate::chrome::colors().warning),
        "running" => ("Выполняется", crate::chrome::colors().accent),
        "queued" => ("В очереди", crate::chrome::colors().accent),
        "succeeded" => ("Успешно", crate::chrome::colors().good),
        "failed" => ("Ошибка", crate::chrome::colors().error),
        "partial" => ("Частично", crate::chrome::colors().warning),
        "cancelled" => ("Отменено", crate::chrome::colors().muted),
        "retry" => ("Повтор", crate::chrome::colors().warning),
        "error" => ("Ошибка задания", crate::chrome::colors().error),
        _ => ("Неизвестный статус", crate::chrome::colors().muted),
    }
}
fn job_row(latest: Option<&Value>, index: usize) -> Option<&Value> {
    let jobs = latest?.get("jobs")?.as_array()?;
    jobs.iter()
        .find(|job| job["index"].as_u64() == Some(index as u64 + 1))
        .or_else(|| jobs.get(index).filter(|job| job.get("index").is_none()))
}
fn period_label(period: &str) -> &'static str {
    match period {
        "future" => "Дата начала ещё не наступила",
        "ended" => "Срок расписания завершён",
        "outside_window" => "Сейчас вне окна запуска",
        "open" => "Окно запуска открыто",
        _ => "Период неизвестен",
    }
}
fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn job_label(row: Option<&Value>, now: i64) -> (String, Color32) {
    let Some(row) = row else {
        return ("Нет данных опроса".into(), crate::chrome::colors().muted);
    };
    let status = row["status"].as_str().unwrap_or("");
    let (label, color) = status_label(status);
    let mut parts = vec![label.to_owned()];
    if let Some(period @ ("future" | "ended" | "outside_window")) = row["period"].as_str() {
        if status == "waiting" {
            parts.clear();
        }
        parts.push(period_label(period).to_owned());
    }
    if status == "blocked"
        && row["blockers"]
            .as_array()
            .is_some_and(|codes| !codes.is_empty())
    {
        parts.push(super::health::issues(&row["blockers"]));
    }
    if status == "retry" {
        if let (Some(attempt), Some(limit)) = (row["attempt"].as_u64(), row["retry_limit"].as_u64())
        {
            if attempt == 0 {
                parts[0] = "Повторная проверка отправки".into();
            } else {
                parts.push(format!("{attempt} из {limit}"));
            }
        }
        if let (Some(next), Some(end)) = (row["retry_at"].as_i64(), row["expires_at"].as_i64()) {
            parts.push(if end <= now {
                "Срок попытки истёк".into()
            } else if next >= end {
                "Срок попытки истечёт до повтора".into()
            } else if next <= now {
                "Ожидание опроса".into()
            } else {
                format!("не ранее чем через {} с", next.saturating_sub(now))
            });
        }
    }
    (parts.join(" · "), color)
}
fn date_text(job: &schedule::Job) -> String {
    let (start, end) = job.dates();
    let mut parts = Vec::new();
    if let Some(start) = start {
        parts.push(format!("С {}", start.format("%d.%m.%Y")));
    }
    parts.push(end.map_or_else(
        || "Без даты окончания".to_owned(),
        |date| format!("По {} включительно", date.format("%d.%m.%Y")),
    ));
    parts.join(" · ")
}
fn progress_summary(latest: Option<&Value>) -> String {
    let Some(value) = latest else {
        return "Расписание: подготовка…".into();
    };
    if value.get("error").is_some() {
        return "Расписание: ошибка".into();
    }
    let jobs = value
        .get("jobs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let count = |names: &[&str]| {
        jobs.iter()
            .filter(|job| {
                job.get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|status| names.contains(&status))
            })
            .count()
    };
    let mut text = format!("Расписание: {} {}", jobs.len(), jobs_word(jobs.len()));
    for (label, names) in [
        ("выполняется", &["running"][..]),
        ("в очереди", &["queued"][..]),
        ("ожидают повтора", &["retry"][..]),
        ("заблокировано", &["blocked"][..]),
        ("ошибок", &["failed", "error"][..]),
    ] {
        let n = count(names);
        if n > 0 {
            text.push_str(&format!(" · {label} {n}"));
        }
    }
    text
}
fn show_verified(ui: &mut egui::Ui, verified: &Verified) {
    let config = &verified.config;
    ui.separator();
    ui.label(RichText::new("Проверенная конфигурация").strong());
    ui.label(format!("Часовой пояс: {}", config.zone.name()));
    ui.label(format!(
        "Пауза опроса: {} с · заряд от {}% · перегрев {} °C",
        config.health.poll_seconds, config.health.min_battery, config.health.max_temperature
    ));
    let mut targets = config
        .health
        .devices
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    for job in &config.jobs {
        if !targets.contains(&job.serial.as_str()) {
            targets.push(&job.serial);
        }
    }
    let targets = if targets.is_empty() {
        "нет".to_owned()
    } else {
        targets.join(", ")
    };
    ui.label(format!("Цели: {targets}"));
    if config.jobs.is_empty() {
        ui.weak("В файле нет заданий расписания.");
    }
    for (index, job) in config.jobs.iter().enumerate() {
        let source = source_for(&verified.source, job, index);
        ui.group(|ui| {
            ui.label(
                RichText::new(format!(
                    "#{} {} · {} ({})",
                    index + 1,
                    job.id,
                    scenario_title(&job.scenario),
                    job.scenario
                ))
                .strong(),
            );
            ui.label(format!("Цель: {}", job.serial));
            ui.label(format!(
                "Параметры: {}",
                params_text(&job.params, &job.scenario)
            ));
            ui.label(timing_text(source));
            ui.label(format!(
                "{} · {}",
                date_text(job),
                period_label(job.period(now_seconds(), config.zone))
            ));
            let retries = source
                .and_then(|r| r.get("retries"))
                .and_then(Value::as_u64)
                .unwrap_or(job.retries as u64);
            let network = source
                .and_then(|r| r.get("requires_network"))
                .and_then(Value::as_bool)
                .unwrap_or(job.requires_network);
            ui.label(format!(
                "Повторы: {retries} · требуется сеть: {}",
                yes_no(network)
            ));
        });
    }
}
type StatusRead = (std::io::Result<(Value, Option<schedule::Config>)>, bool);
#[derive(Default)]
struct Background {
    config: Option<schedule::Config>,
    reader: Option<std::thread::JoinHandle<StatusRead>>,
    state: Option<Value>,
    refreshed: Option<std::time::Instant>,
    pending: Option<std::thread::JoinHandle<Result<&'static str, &'static str>>>,
    message: Option<Result<&'static str, &'static str>>,
    login: bool,
    approve_login: bool,
}

impl Background {
    fn launch(
        &mut self,
        work: impl FnOnce() -> Result<&'static str, &'static str> + Send + 'static,
    ) {
        if self.pending.is_none() {
            self.message = None;
            self.pending = Some(std::thread::spawn(work));
        }
    }

    fn poll(&mut self, ui: &egui::Ui, verified: Option<&Verified>) {
        if self.pending.as_ref().is_some_and(|job| job.is_finished()) {
            self.message = Some(
                self.pending
                    .take()
                    .unwrap()
                    .join()
                    .unwrap_or(Err("Ошибка фоновой операции.")),
            );
            self.refreshed = None;
        }
        if self.reader.is_some()
            && self
                .refreshed
                .is_some_and(|start| start.elapsed() > Duration::from_secs(5))
        {
            self.refreshed = None;
            self.state = None;
            self.config = None;
        }
        if self.reader.as_ref().is_some_and(|job| job.is_finished()) {
            self.state = None;
            self.config = None;
            let result = self.reader.take().unwrap().join().ok();
            if let Some((snapshot, login)) = result.filter(|_| self.refreshed.is_some()) {
                self.login = login;
                if let Ok((state, config)) = snapshot {
                    self.state = Some(state);
                    self.config = config;
                }
            }
        }
        let interval = Duration::from_secs(2);
        if self.reader.is_none() && self.refreshed.is_none_or(|t| t.elapsed() >= interval) {
            let raw = verified.map(|v| v.raw.clone());
            let ctx = ui.ctx().clone();
            self.reader = Some(std::thread::spawn(move || {
                let snapshot = service::desktop_status(raw.as_deref());
                let login = service::login_enabled();
                ctx.request_repaint();
                (snapshot, login)
            }));
            self.refreshed = Some(std::time::Instant::now());
        }
        ui.ctx()
            .request_repaint_after(if self.pending.is_some() || self.reader.is_some() {
                Duration::from_millis(150)
            } else {
                interval
            });
    }

    fn active(&self) -> bool {
        self.state.as_ref().is_some_and(|v| v["running"] == true)
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        if self.pending.is_some() {
            ui.label("Выполняется операция с расписанием…");
        }
        if let Some(result) = self.message {
            match result {
                Ok(msg) => ui.label(msg),
                Err(msg) => ui.colored_label(crate::chrome::colors().error, msg),
            };
        }
        if self.active() {
            let state = self.state.as_ref().unwrap();
            ui.strong(format!(
                "В фоне · устройств {} · заданий {} · опрос каждые {} с",
                state["devices"], state["jobs"], state["poll_seconds"]
            ));
            let report = &state["latest"];
            ui.label(progress_summary((!report.is_null()).then_some(report)));
            show_health(ui, report, self.config.as_ref());
            if self.config.is_none() && state["jobs"].as_u64().unwrap_or(0) > 0 {
                ui.weak("Чтобы увидеть названия заданий и телефонов, проверьте исходный файл работающего расписания.");
            }
            for i in 0..state["jobs"].as_u64().unwrap_or(0).min(80) as usize {
                let row = job_row(Some(report), i);
                let (label, color) = job_label(row, now_seconds());
                let device = row
                    .and_then(|v| v["device_index"].as_u64())
                    .map(|n| format!(" · Устройство {n}"))
                    .unwrap_or_default();
                let title = self
                    .config
                    .as_ref()
                    .and_then(|cfg| cfg.jobs.get(i))
                    .map(|job| format!("{} · {}", job.id, scenario_title(&job.scenario)))
                    .unwrap_or_else(|| format!("Задание {}", i + 1));
                ui.colored_label(color, format!("{title}{device} · {label}"));
            }
        } else if self.state.is_none() {
            ui.colored_label(
                crate::chrome::colors().error,
                "Состояние фонового наблюдения недоступно.",
            );
        }
        if (self.active() || self.state.is_none())
            && ui
                .add_enabled(
                    self.pending.is_none(),
                    egui::Button::new("Остановить фоновое наблюдение"),
                )
                .clicked()
        {
            self.launch(|| {
                service::stop()
                    .map(|_| "Фоновое наблюдение остановлено.")
                    .map_err(|_| "Остановка не подтверждена. Проверьте состояние.")
            });
        }
        if self.login {
            ui.label(
                "Запуск расписания при входе разрешён. Остановка наблюдения сохраняет разрешение.",
            );
            if ui
                .add_enabled(
                    self.pending.is_none(),
                    egui::Button::new("Отменить запуск расписания при входе"),
                )
                .clicked()
            {
                self.launch(|| {
                    service::disable_login()
                        .map(|_| "Разрешение снято. Текущее наблюдение продолжится.")
                        .map_err(|_| "Не удалось снять разрешение.")
                });
            }
        }
        ui.separator();
    }
}

fn show_health(ui: &mut egui::Ui, report: &Value, config: Option<&schedule::Config>) {
    if let Some(rows) = report["health"]["devices"].as_array() {
        for row in rows {
            let Some(i) = row["index"].as_u64().and_then(|i| i.checked_sub(1)) else {
                continue;
            };
            let serial = config
                .and_then(|cfg| cfg.health.devices.get(i as usize))
                .cloned()
                .unwrap_or_else(|| format!("Устройство {}", i + 1));
            let level = row["level"]
                .as_u64()
                .map(|n| format!("{n}%"))
                .unwrap_or_else(|| "—".into());
            let temp = row["temperature_c"]
                .as_f64()
                .map(|n| format!("{n:.1} °C"))
                .unwrap_or_else(|| "—".into());
            let issues = super::health::issues(&row["issues"]);
            ui.label(format!("{serial} · {level} · {temp}  {issues}"));
        }
    }
    match report["hub"].as_str() {
        Some("ok") => {
            ui.label("Hub доступен");
        }
        Some(_) => {
            ui.colored_label(crate::chrome::colors().error, "Не удалось проверить Hub");
        }
        None => {}
    }
    if let Some(status) = report["telegram"].as_str() {
        ui.label(match status {
            "sent" => "Telegram · уведомление отправлено",
            "failed" => "Telegram · ошибка доставки",
            "cooldown" => "Telegram · пауза перед новой попыткой",
            _ => "Telegram · новых уведомлений нет",
        });
    }
}
impl Panel {
    pub(super) fn resume_login(&mut self) {
        if service::login_enabled() {
            self.bg.launch(|| {
                service::resume_login()
                    .map(|_| "Фоновое наблюдение включено.")
                    .map_err(|_| {
                        "Автозапуск не удался. Проверьте файл расписания и разрешите запуск заново."
                    })
            });
        }
    }

    pub(super) fn activity(&self, alias: impl Fn(&str) -> String) -> Vec<Activity> {
        let now = now_seconds();
        if self.bg.active() && self.bg.config.is_none() {
            let state = self.bg.state.as_ref().unwrap();
            let latest = &state["latest"];
            return (0..state["jobs"].as_u64().unwrap_or(0).min(80) as usize)
                .filter_map(|i| {
                    let row = job_row(Some(latest), i);
                    if row.is_some_and(|v| v["period"] == "ended") {
                        return None;
                    }
                    // A background snapshot has no trusted serial or job name.
                    let phone = row
                        .and_then(|v| v["device_index"].as_u64())
                        .map_or_else(|| "—".into(), |n| format!("Устройство {n}"));
                    let status = if row.is_some_and(|v| v["period"] == "future") {
                        "Ожидает даты начала"
                    } else {
                        "По расписанию"
                    };
                    Some(Activity {
                        local: None,
                        note: format!("Фоновое задание {} · {}", i + 1, job_label(row, now).0),
                        cells: [
                            format!("Задание {}", i + 1),
                            phone,
                            status.into(),
                            job_label(row, now).0,
                        ],
                    })
                })
                .collect();
        }
        let background = self.bg.active();
        let local_report = self.handle.as_ref().and_then(|h| h.latest());
        let (config, running, latest) = if background {
            let report = &self.bg.state.as_ref().unwrap()["latest"];
            (
                self.bg.config.as_ref(),
                true,
                (!report.is_null()).then_some(report),
            )
        } else {
            (
                self.running.as_ref().or(self.bg.config.as_ref()),
                self.handle.as_ref().is_some_and(|h| !h.finished()),
                local_report.as_ref(),
            )
        };
        let Some(config) = config else {
            return Vec::new();
        };
        let mut jobs: Vec<_> = config.jobs.iter().enumerate().collect();
        // Keep the original index for the health report even after sorting the table.
        let rank = |job: &schedule::Job| match job.period(now, config.zone) {
            "future" => 1,
            _ if running => 0,
            _ => 2,
        };
        jobs.sort_by(|(_, a), (_, b)| (rank(a), &a.id).cmp(&(rank(b), &b.id)));
        jobs.into_iter()
            .filter_map(|(index, job)| {
                let status = match job.period(now, config.zone) {
                    "ended" => return None,
                    "future" => "Ожидает даты начала",
                    _ if !background && self.stop_requested && running => "Остановка…",
                    _ if running => "По расписанию",
                    _ => "Планировщик остановлен",
                };
                let end = job.dates().1.map_or_else(
                    || "Без даты окончания".into(),
                    |t| format!("До {}", t.format("%d.%m.%Y")),
                );
                let phone = alias(&job.serial);
                let mut note = format!("{} · {} · {}", job.id, date_text(job), config.zone);
                if let Some(row) = job_row(latest, index) {
                    note.push_str(" · ");
                    note.push_str(&job_label(Some(row), now).0);
                }
                Some(Activity {
                    local: Some((
                        scheduler::fingerprint(job),
                        job.scenario.clone(),
                        job.serial.clone(),
                    )),
                    note,
                    cells: [
                        scenario_title(&job.scenario).into(),
                        if phone.is_empty() {
                            job.serial.clone()
                        } else {
                            phone
                        },
                        status.into(),
                        end,
                    ],
                })
            })
            .collect()
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        ui.collapsing(TITLE, |ui| self.content(ui));
    }

    pub(super) fn badge(&mut self, ui: &mut egui::Ui) -> bool {
        self.bg.poll(ui, self.verified.as_ref());
        let text = match &self.handle {
            _ if self.bg.pending.is_some() => "Расписание: ожидание…".to_owned(),
            _ if self.bg.state.is_none() && self.bg.reader.is_some() => {
                "Расписание: проверка…".to_owned()
            }
            _ if self.bg.state.is_none() => "Расписание: нет связи".to_owned(),
            _ if self.bg.active() => "Расписание: в фоне".to_owned(),
            _ if self.bg.message.is_some_and(|m| m.is_err()) => "Расписание: ошибка".to_owned(),
            None => "Расписание: не запущено".to_owned(),
            Some(handle) if handle.finished() => {
                if self.stop_requested {
                    "Расписание: остановлено".to_owned()
                } else if handle.latest().is_some_and(|v| v.get("error").is_some()) {
                    "Расписание: ошибка".to_owned()
                } else {
                    "Расписание: завершено".to_owned()
                }
            }
            Some(_) if self.stop_requested => "Расписание: остановка…".to_owned(),
            Some(handle) => {
                ui.ctx().request_repaint_after(Duration::from_secs(1));
                progress_summary(handle.latest().as_ref())
            }
        };
        ui.small_button(text)
            .on_hover_text("Диагностика по расписанию · Скрипты")
            .clicked()
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        self.bg.controls(ui);
        ui.label("Полный путь к существующему файлу конфигурации:");
        if ui
            .add(egui::TextEdit::singleline(&mut self.path).desired_width(f32::INFINITY))
            .changed()
        {
            self.reset_check();
        }
        if ui
            .add_enabled(!self.path.trim().is_empty(), egui::Button::new("Проверить"))
            .clicked()
        {
            self.check();
        }
        ui.weak("Смена пути сбрасывает проверку и не меняет уже запущенный план.");
        if let Some(error) = self.error {
            ui.colored_label(crate::chrome::colors().error, error);
        }
        let mut start_clicked = None;
        if let Some(verified) = &self.verified {
            show_verified(ui, verified);
            if verified.config.check_hub {
                ui.label("Проверка Hub через сохранённое подключение при каждом опросе.");
            }
            if verified.config.telegram {
                ui.label("В настроенный чат Telegram уйдут только коды критических проблем.");
            }
            let external = verified.config.check_hub || verified.config.telegram;
            if external {
                ui.checkbox(
                    &mut self.consent,
                    "Разрешаю указанные сетевые запросы для этого запуска",
                );
            }
            let active = self.bg.active()
                || self.bg.pending.is_some()
                || self.bg.state.is_none()
                || self
                    .handle
                    .as_ref()
                    .is_some_and(|handle| !handle.finished());
            if ui
                .add_enabled(
                    !active && (!external || self.consent),
                    egui::Button::new("Наблюдать до закрытия окна"),
                )
                .on_hover_text("Запускает только проверенную неизменённую конфигурацию")
                .clicked()
            {
                start_clicked = Some(false);
            }
            if ui
                .add_enabled(
                    !active && (!external || self.consent),
                    egui::Button::new("Запустить в фоне"),
                )
                .on_hover_text("Продолжать создавать задания после закрытия окна")
                .clicked()
            {
                start_clicked = Some(true);
            }
            if !self.bg.login {
                ui.weak("Для запуска при входе включите автозапуск приложения в «Настройках». При изменении файла потребуется повторная проверка.");
                ui.checkbox(&mut self.bg.approve_login, if external {"Разрешаю при каждом входе запускать этот план со всеми указанными сетевыми запросами"} else {"Разрешаю запускать этот план при каждом входе"});
                if ui
                    .add_enabled(
                        self.bg.approve_login && self.bg.pending.is_none(),
                        egui::Button::new("Сохранить разрешение"),
                    )
                    .clicked()
                {
                    let path = verified.path.clone();
                    let raw = verified.raw.clone();
                    self.bg.approve_login = false;
                    self.bg.launch(move || {
                        service::enable_login(Path::new(&path), &raw)
                            .map(|_| "Разрешение сохранено.")
                            .map_err(|_| "Не удалось сохранить разрешение. Проверьте файл заново.")
                    });
                }
            }
            if active {
                ui.weak("Чтобы запустить новый план, сначала остановите текущее наблюдение.");
            }
        }
        if let Some(background) = start_clicked {
            self.start(background);
        }
        if !self.bg.active() {
            self.progress(ui);
        }
    }

    fn reset_check(&mut self) {
        self.bg.refreshed = None;
        self.bg.approve_login = false;
        self.bg.message = None;
        self.consent = false;
        self.verified = None;
        self.error = None;
    }
    fn check(&mut self) {
        self.reset_check();
        match load_verified(self.path.trim()) {
            Ok(verified) => self.verified = Some(verified),
            Err(error) => self.error = Some(error),
        }
    }

    fn start(&mut self, background: bool) {
        let Some(verified) = self.verified.as_ref() else {
            return;
        };
        if self
            .handle
            .as_ref()
            .is_some_and(|handle| !handle.finished())
        {
            return;
        }
        if !verified.unchanged(self.path.trim()) {
            self.verified = None;
            self.error = Some(CHANGED_ERROR);
            return;
        }
        if (verified.config.check_hub || verified.config.telegram) && !self.consent {
            return;
        }
        self.consent = false;
        self.error = None;
        self.bg.message = None;
        if background {
            let raw = verified.raw.clone();
            self.handle = None;
            self.running = None;
            self.bg.launch(move || {
                service::start(&raw)
                    .map(|_| "Фоновое наблюдение запущено. Окно можно закрыть.")
                    .map_err(|_| "Не удалось запустить план. Проверьте, не занят ли планировщик.")
            });
            return;
        }
        let config = verified.config.clone();
        match scheduler::start(config.clone()) {
            Ok(handle) => {
                self.running = Some(config);
                self.handle = Some(handle);
                self.stop_requested = false;
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn progress(&mut self, ui: &mut egui::Ui) {
        let Some(handle) = &self.handle else { return };
        let finished = handle.finished();
        let latest = handle.latest();
        ui.separator();
        ui.label(RichText::new("Ход наблюдения").strong());
        if finished {
            if self.stop_requested {
                ui.label("Наблюдение остановлено.");
            } else if latest.as_ref().is_some_and(|v| v.get("error").is_some()) {
                ui.colored_label(
                    crate::chrome::colors().error,
                    "Планировщик остановлен из-за ошибки журнала.",
                );
            } else {
                ui.label("Планировщик остановлен.");
            }
        } else if self.stop_requested {
            ui.label("Остановка…");
        } else {
            ui.label("Наблюдение запущено.");
        }
        if let Some(report) = &latest {
            show_health(ui, report, self.running.as_ref());
        }
        let failed = latest.as_ref().is_some_and(|v| v.get("error").is_some());
        if failed {
            ui.colored_label(
                crate::chrome::colors().error,
                "Ошибка планировщика. Детали не содержат данных устройств.",
            );
        } else {
            let jobs = self
                .running
                .as_ref()
                .map(|c| c.jobs.as_slice())
                .unwrap_or(&[]);
            if jobs.is_empty() && latest.is_some() {
                ui.weak("Нет заданий в расписании.");
            }
            for (index, job) in jobs.iter().enumerate() {
                let (label, color) = job_label(job_row(latest.as_ref(), index), now_seconds());
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "#{} {} · {} · {}",
                        index + 1,
                        job.id,
                        job.serial,
                        scenario_title(&job.scenario)
                    ));
                    ui.colored_label(color, label);
                });
            }
        }
        ui.weak("Уже запущенные задания продолжатся после закрытия приложения. Новые запуски выполняются, только пока приложение открыто.");
        let stop_clicked =
            !finished && !self.stop_requested && ui.button("Остановить наблюдение").clicked();
        if stop_clicked {
            if let Some(handle) = &self.handle {
                handle.stop();
            }
            self.stop_requested = true;
        }
        if !finished {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    const VALID: &[u8] = br#"{"timezone":"Europe/Samara","schedules":[{"id":"diag","serial":"PHONE","scenario":"usb_diagnostics","params":{"check_frame":true},"every_seconds":3600,"window":["08:00","20:00"],"requires_network":true}]}"#;
    #[test]
    fn schedule_order_preserves_the_original_report_index() {
        let cfg = schedule::parse_autonomy(
            br#"{"schedules":[
            {"id":"a","serial":"FUTURE","start_date":"2099-01-01","every_seconds":3600},
            {"id":"c","serial":"SECOND","every_seconds":3600},
            {"id":"b","serial":"FIRST","every_seconds":3600},
            {"id":"d","serial":"ENDED","end_date":"2020-01-01","every_seconds":3600}
        ]}"#,
        )
        .unwrap();
        let mut panel = Panel::default();
        panel.bg.config = Some(cfg);
        panel.bg.state = Some(json!({"running":true,"jobs":4,"latest":{"jobs":[
            {"index":2,"status":"blocked"},{"index":3,"status":"running"}
        ]}}));
        let active = panel.activity(|_| String::new());
        assert_eq!(
            active
                .iter()
                .map(|r| r.cells[1].as_str())
                .collect::<Vec<_>>(),
            ["FIRST", "SECOND", "FUTURE"]
        );
        assert!(active[0].note.contains("Выполняется"));
        panel.bg.state = Some(json!({"running":false}));
        let stopped = panel.activity(|_| String::new());
        assert_eq!(
            stopped
                .iter()
                .map(|r| r.cells[1].as_str())
                .collect::<Vec<_>>(),
            ["FUTURE", "FIRST", "SECOND"]
        );
    }
    #[test]
    fn matched_background_job_links_to_local_attempt_and_drops_stale_identity() {
        let mut panel = Panel::default();
        let config = schedule::parse_autonomy(VALID).unwrap();
        let key = scheduler::fingerprint(&config.jobs[0]);
        panel.bg.config = Some(config);
        panel.bg.state = Some(json!({"running":true,"jobs":1,"latest":{"jobs":[
            {"index":1,"device_index":1,"status":"blocked","blockers":["BATTERY_LOW"]}
        ]}}));
        let rows = panel.activity(|s| {
            assert_eq!(s, "PHONE");
            "Личный".into()
        });
        assert_eq!(rows.len(), 1);
        assert!(rows[0].matches(&key, "usb_diagnostics", &["PHONE".into()]));
        assert_eq!(rows[0].cells[1], "Личный");
        assert_eq!(rows[0].cells[2], "По расписанию");
        assert!(rows[0].note.contains("diag"));
        assert!(rows[0].note.contains("Europe/Samara"));
        panel.bg.state = Some(json!({"running":false}));
        let stopped = panel.activity(|_| String::new());
        assert_eq!(stopped[0].cells[2], "Планировщик остановлен");
        assert_ne!(stopped[0].note, rows[0].note);
        panel.bg.config = None;
        assert!(panel.activity(|_| panic!()).is_empty());
    }

    #[test]
    fn active_table_separates_background_indices_from_local_aliases() {
        let mut panel = Panel::default();
        panel.running = Some(schedule::parse_autonomy(VALID).unwrap());
        let local = panel.activity(|_| "Личный".into());
        assert_eq!(local[0].cells[1], "Личный");
        let key = local[0].fingerprint().unwrap();
        assert!(local[0].matches(key, "usb_diagnostics", &["PHONE".into()]));
        assert!(!local[0].matches(key, "readiness", &["PHONE".into()]));
        assert!(!local[0].matches("wrong", "usb_diagnostics", &["PHONE".into()]));
        assert!(!local[0].matches(key, "usb_diagnostics", &["OTHER".into()]));
        assert!(!local[0].matches(key, "usb_diagnostics", &["PHONE".into(), "OTHER".into()]));
        assert!(local[0].note.contains("Europe/Samara"));
        assert_eq!(local[0].cells[2], "Планировщик остановлен");
        panel.bg.state = Some(json!({"running":true,"jobs":2,"latest":{"jobs":[
            {"index":2,"period":"ended","device_index":2},
            {"index":1,"period":"future","device_index":3,"status":"waiting"}
        ]}}));
        let background = panel.activity(|_| panic!("unverified device"));
        assert_eq!(background.len(), 1);
        assert!(background[0].fingerprint().is_none());
        assert!(!background[0].note.contains("PHONE"));
        assert_eq!(background[0].cells[1], "Устройство 3");
        assert_eq!(background[0].cells[2], "Ожидает даты начала");
    }

    #[test]
    fn revalidation_discards_both_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("schedule.json");
        fs::write(&file, VALID).unwrap();
        let mut panel = Panel {
            path: file.to_str().unwrap().into(),
            ..Panel::default()
        };
        panel.check();
        assert!(panel.verified.is_some());
        panel.consent = true;
        panel.bg.approve_login = true;
        panel.check();
        assert!(!panel.consent && !panel.bg.approve_login);
        fs::write(&file, b"{}").unwrap();
        panel.start(true);
        assert!(panel.bg.pending.is_none());
        assert_eq!(panel.error, Some(CHANGED_ERROR));
    }

    #[test]
    fn validates_existing_full_path_and_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autonomy.json");
        fs::write(&path, VALID).unwrap();
        assert!(load_verified(path.to_str().unwrap()).is_ok());
        assert_eq!(load_verified("relative.json").err(), Some(PATH_ERROR));
        assert_eq!(
            load_verified(dir.path().to_str().unwrap()).err(),
            Some(PATH_ERROR)
        );
        assert_eq!(
            load_verified(dir.path().join("missing.json").to_str().unwrap()).err(),
            Some(PATH_ERROR)
        );
        let big = dir.path().join("big.json");
        fs::write(&big, vec![b' '; READ_LIMIT]).unwrap();
        assert_eq!(
            read_limited(big.to_str().unwrap()).unwrap_err(),
            "Файл конфигурации больше 64 КБ."
        );
        let exact = dir.path().join("exact.json");
        let mut padded = VALID.to_vec();
        padded.resize(MAX_BYTES, b' ');
        fs::write(&exact, padded).unwrap();
        assert!(load_verified(exact.to_str().unwrap()).is_ok());
    }

    #[test]
    fn change_of_file_or_path_invalidates_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("autonomy.json");
        fs::write(&path, VALID).unwrap();
        let full = path.to_str().unwrap().to_owned();
        let verified = load_verified(&full).unwrap();
        assert!(verified.unchanged(&full));
        fs::write(&path, br#"{"schedules":[]}"#).unwrap();
        assert!(!verified.unchanged(&full));
        fs::write(&path, VALID).unwrap();
        let other = dir.path().join("other.json");
        fs::write(&other, VALID).unwrap();
        assert!(!verified.unchanged(other.to_str().unwrap()));
        fs::remove_file(&path).unwrap();
        assert!(!verified.unchanged(&full));
    }

    #[test]
    fn status_labels_are_russian_and_unknown_is_safe() {
        for (code, label) in [
            ("waiting", "Ожидает времени запуска"),
            ("blocked", "Заблокировано"),
            ("running", "Выполняется"),
            ("queued", "В очереди"),
            ("succeeded", "Успешно"),
            ("failed", "Ошибка"),
            ("partial", "Частично"),
            ("cancelled", "Отменено"),
            ("retry", "Повтор"),
            ("error", "Ошибка задания"),
        ] {
            assert_eq!(status_label(code).0, label);
        }
        assert_eq!(status_label("secret").0, "Неизвестный статус");
    }

    #[test]
    fn shows_check_frame_and_source_times() {
        let source: Value = serde_json::from_slice(VALID).unwrap();
        let row = &source["schedules"][0];
        assert!(params_text(&row["params"], "usb_diagnostics").contains("check_frame: да"));
        assert_eq!(
            params_text(&json!({}), "usb_diagnostics"),
            "check_frame: нет"
        );
        let timing = timing_text(Some(row));
        assert!(timing.contains("Окно: 08:00–20:00"));
        assert!(timing.contains("Интервал: каждые 3600 с"));
        assert_eq!(jobs_word(1), "задание");
        assert_eq!(jobs_word(3), "задания");
        assert_eq!(jobs_word(5), "заданий");
        let summary = progress_summary(Some(&json!({"timestamp": 1, "jobs": [
            {"index": 1, "status": "running"}, {"index": 2, "status": "failed"}
        ]})));
        assert!(summary.contains("выполняется 1") && summary.contains("ошибок 1"));
    }

    #[test]
    fn blocked_rows_follow_explicit_indices_and_ignore_unknown_data() {
        let latest = json!({"jobs":[{"index":2,"status":"blocked","period":"outside_window","blockers":["BATTERY_LOW","PRIVATE"]}]});
        assert!(job_row(Some(&latest), 0).is_none());
        let label = job_label(job_row(Some(&latest), 1), 0).0;
        assert!(label.contains("Низкий заряд") && label.contains("вне окна"));
        assert!(!label.contains("PRIVATE"));
        assert_eq!(
            job_label(Some(&json!({"status":"waiting","period":"ended"})), 0).0,
            "Срок расписания завершён"
        );
        assert_eq!(job_label(Some(&json!({"status":"retry"})), 0).0, "Повтор");
    }
    #[test]
    fn date_preview_and_inclusive_end_match_calendar() {
        let cfg=schedule::parse(br#"{"schedules":[{"id":"a","serial":"A","every_seconds":60,"start_date":"2026-02-01","end_date":"2026-03-01"}]}"#).unwrap();
        assert_eq!(
            date_text(&cfg.jobs[0]),
            "С 01.02.2026 · По 01.03.2026 включительно"
        );
    }
    #[test]
    fn retry_time_is_a_lower_bound_not_a_guaranteed_start() {
        let row =
            json!({"status":"retry","attempt":1,"retry_limit":2,"retry_at":120,"expires_at":140});
        let text = job_label(Some(&row), 100).0;
        assert!(text.contains("1 из 2") && text.contains("через 20 с"));
        assert!(job_label(Some(&row), 120).0.contains("Ожидание опроса"));
        assert!(job_label(Some(&row), 140).0.contains("истёк"));
    }
}
