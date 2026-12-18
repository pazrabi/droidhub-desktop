use droidhub_core::{
    input,
    usb::{Device, Session},
};
use eframe::egui;
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

struct Window {
    child: Child,
    _lease: input::Lease,
}
impl Drop for Window {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn run(
    paths: super::tools::Paths,
    serial: &str,
    tid: &str,
    title: &str,
    stop: mpsc::Receiver<()>,
    ready: mpsc::Sender<()>,
) -> Result<(), String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while super::video::active(serial) {
        if std::time::Instant::now() >= deadline {
            return Err("Предпросмотр ещё удерживает экран. Повторите открытие.".into());
        }
        if !matches!(
            stop.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            return Ok(());
        }
    }
    let lease = input::claim(&super::history::storage_dir().join("device-input"), serial)?;
    let session = Session::open()?;
    Device::new(serial, tid).read("transport", &Value::Null)?;
    session.check()?;
    if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        return Ok(());
    }
    let scrcpy = paths
        .scrcpy
        .ok_or("Укажите путь к scrcpy в диагностике USB")?;
    let mut cmd = Command::new(&scrcpy);
    super::tools::local(&mut cmd);
    super::tools::configure_scrcpy(&mut cmd, &scrcpy)?;
    if let Some(adb) = paths.adb {
        cmd.env("ADB", adb);
    }
    let child = cmd
        .args(["-s", serial, "--max-size=720", "--no-audio"])
        .arg(format!(
            "--window-title=DroidHub: {}",
            if title.is_empty() { serial } else { title }
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Не удалось открыть scrcpy: {e}"))?;
    let mut window = Window {
        child,
        _lease: lease,
    };
    let _ = ready.send(());
    while matches!(
        stop.recv_timeout(Duration::from_millis(150)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ) {
        session.check()?;
        if let Some(status) = window.child.try_wait().map_err(|e| e.to_string())? {
            if !status.success() {
                return Err(format!("scrcpy завершился с кодом {status}"));
            }
            break;
        }
    }
    Ok(())
}
struct Job {
    tid: String,
    stop: mpsc::Sender<()>,
    ready: mpsc::Receiver<()>,
    running: bool,
    thread: thread::JoinHandle<Result<(), String>>,
}
#[derive(Default)]
pub struct Screens {
    jobs: BTreeMap<String, Job>,
    queue: VecDeque<(String, String, super::tools::Paths)>,
    failed: BTreeMap<String, (String, String)>,
    message: String,
    pending: Option<(String, String, (String, String))>,
    reconciling: Option<mpsc::Receiver<String>>,
}

fn valid(rows: &[Value], serial: &str, tid: &str) -> bool {
    super::park_selection::valid(rows, serial, tid)
}
impl Screens {
    pub(super) fn fits(&self, targets: &[(String, String)]) -> bool {
        if targets.iter().any(|(s, t)| {
            self.jobs.get(s).is_some_and(|j| j.tid != *t)
                || self
                    .queue
                    .iter()
                    .any(|(queued, tid, _)| queued == s && tid != t)
        }) {
            return false;
        }
        let needed = targets
            .iter()
            .filter(|(s, _)| {
                !self.jobs.contains_key(s) && !self.queue.iter().any(|(queued, _, _)| queued == s)
            })
            .count();
        self.jobs.len() + self.queue.len() + needed <= 20
    }
    pub(super) fn enqueue(&mut self, serial: &str, tid: &str, paths: &super::tools::Paths) {
        if self.jobs.contains_key(serial) || self.queue.iter().any(|(s, _, _)| s == serial) {
            return;
        }
        if self.jobs.len() + self.queue.len() >= 20 {
            self.message = "Лимит открытых окон — 20".into();
            return;
        }
        self.failed.remove(serial);
        self.queue
            .push_back((serial.into(), tid.into(), paths.clone()));
    }
    fn retry_failed(&mut self, selected: &BTreeMap<String, String>, paths: &super::tools::Paths) {
        self.message.clear();
        for (s, t) in selected {
            if self
                .failed
                .get(s)
                .is_some_and(|(previous, _)| previous == t)
            {
                self.enqueue(s, t, paths);
            }
        }
    }
    fn prune(&mut self, rows: &[Value]) {
        self.queue.retain(|(s, t, _)| valid(rows, s, t));
        self.failed.retain(|s, (t, _)| valid(rows, s, t));
    }
    pub fn poll(&mut self, rows: &[Value], alias: impl Fn(&str) -> String) {
        if let Some(rx) = &self.reconciling {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {}
                reply => {
                    self.message =
                        reply.unwrap_or_else(|_| "Сверка прервана. Проверьте журнал ввода.".into());
                    self.reconciling = None;
                }
            }
        }
        self.prune(rows);
        let mut finished = vec![];
        for (serial, j) in &mut self.jobs {
            if !valid(rows, serial, &j.tid) {
                let _ = j.stop.send(());
            }
            if j.ready.try_recv().is_ok() {
                j.running = true;
            }
            if j.thread.is_finished() {
                finished.push(serial.clone());
            }
        }
        for serial in finished {
            let j = self.jobs.remove(&serial).unwrap();
            if let Err(e) = j
                .thread
                .join()
                .unwrap_or_else(|_| Err("Сбой открытия окна".into()))
            {
                if valid(rows, &serial, &j.tid) {
                    self.failed.insert(serial, (j.tid, e));
                }
            }
        }
        while !self.jobs.values().any(|j| !j.running) {
            let Some((serial, tid, paths)) = self.queue.pop_front() else {
                break;
            };
            let (tx, rx) = mpsc::channel();
            let (ready, notify) = mpsc::channel();
            let (device, transport) = (serial.clone(), tid.clone());
            let title = alias(&serial);
            let handle = thread::spawn(move || run(paths, &device, &transport, &title, rx, ready));
            self.jobs.insert(
                serial,
                Job {
                    tid,
                    stop: tx,
                    ready: notify,
                    running: false,
                    thread: handle,
                },
            );
        }
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        selected: &BTreeMap<String, String>,
        paths: &super::tools::Paths,
    ) {
        let directory = super::history::storage_dir().join("device-input");
        if self.reconciling.is_some() {
            ui.spinner();
            ui.label("Проверяется подключение телефона…");
        } else if selected.len() != 1 {
            self.pending = None
        } else if let Some((serial, tid)) = selected.first_key_value() {
            if self
                .pending
                .as_ref()
                .is_some_and(|(s, t, _)| s != serial || t != tid)
            {
                self.pending = None
            }
            if ui.button("Проверить незавершённую команду USB").clicked()
            {
                self.pending = None;
                match input::pending(&directory, serial) {
                    Ok(Some(item)) => {
                        self.message.clear();
                        self.pending = Some((serial.clone(), tid.clone(), item))
                    }
                    Ok(None) => self.message = "Незавершённых команд нет".into(),
                    Err(e) => self.message = e,
                }
            }
            if let Some((_, _, item)) = &self.pending {
                ui.label(format!(
                    "{serial} · {} · Проверьте результат на телефоне. Повторной отправки не будет.",
                    item.1
                ));
                if ui
                    .button("Я сверил состояние телефона. Снять блокировку")
                    .clicked()
                {
                    let (tx, rx) = mpsc::channel();
                    let (device, transport, expected, ctx) =
                        (serial.clone(), tid.clone(), item.clone(), ui.ctx().clone());
                    self.reconciling = Some(rx);
                    self.message.clear();
                    thread::spawn(move || {
                        let reply =
                            input::reconcile_usb(&directory, &device, &transport, &expected)
                                .err()
                                .unwrap_or_else(|| "Сверка записана".into());
                        let _ = tx.send(reply);
                        ctx.request_repaint();
                    });
                    self.pending = None;
                }
            }
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !selected.is_empty(),
                    egui::Button::new("Управлять через scrcpy"),
                )
                .clicked()
            {
                self.message.clear();
                for (serial, tid) in selected {
                    self.enqueue(serial, tid, paths);
                }
            }
            let retry_count = selected
                .iter()
                .filter(|(s, t)| self.failed.get(*s).is_some_and(|(tid, _)| tid == *t))
                .count();
            if retry_count > 0
                && ui
                    .button(format!("Повторить ошибки выбранных ({retry_count})"))
                    .clicked()
            {
                self.retry_failed(selected, paths);
            }
            if (!self.jobs.is_empty() || !self.queue.is_empty())
                && ui.button("Закрыть все").clicked()
            {
                self.stop();
            }
        });
        if !self.message.is_empty() {
            ui.colored_label(crate::chrome::colors().error, &self.message);
        }
        let mut retry = None;
        let mut cancel = None;
        egui::ScrollArea::vertical()
            .id_salt("scrcpy_windows")
            .max_height(105.)
            .show(ui, |ui| {
                for (serial, (tid, error)) in &self.failed {
                    ui.horizontal(|ui| {
                        ui.monospace(serial);
                        ui.colored_label(crate::chrome::colors().error, error);
                        if ui.small_button("Повторить").clicked() {
                            retry = Some((serial.clone(), tid.clone()))
                        }
                    });
                }
                for (serial, _, _) in &self.queue {
                    ui.horizontal(|ui| {
                        ui.monospace(serial);
                        ui.label("Ожидает запуска");
                        if ui.small_button("Отменить").clicked() {
                            cancel = Some(serial.clone())
                        }
                    });
                }
                for (serial, j) in &self.jobs {
                    ui.horizontal(|ui| {
                        ui.monospace(serial);
                        ui.label(if j.running {
                            "Открыт"
                        } else {
                            "Проверка USB…"
                        });
                        if ui.small_button("Закрыть").clicked() {
                            let _ = j.stop.send(());
                        }
                    });
                }
            });
        if let Some((serial, tid)) = retry {
            self.enqueue(&serial, &tid, paths);
        }
        if let Some(serial) = cancel {
            self.queue.retain(|(s, _, _)| s != &serial);
        }
        if !self.jobs.is_empty() || !self.queue.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_millis(300));
        }
    }
    pub(super) fn queued_count(&self) -> usize {
        self.queue.len()
    }
    pub(super) fn running_count(&self) -> usize {
        self.jobs.values().filter(|j| j.running).count()
    }
    pub(super) fn has_windows(&self) -> bool {
        !self.jobs.is_empty() || !self.queue.is_empty()
    }
    pub(super) fn stop(&mut self) {
        self.queue.clear();
        for j in self.jobs.values() {
            let _ = j.stop.send(());
        }
    }
}
impl Drop for Screens {
    fn drop(&mut self) {
        self.stop();
        for (_, j) in std::mem::take(&mut self.jobs) {
            let _ = j.thread.join();
        }
    }
}
#[test]
fn stops_on_replacement_or_conflict() {
    let a = serde_json::json!({"serial":"A","transport":"1","usb":"1","status":"ready"});
    assert!(valid(std::slice::from_ref(&a), "A", "1"));
    assert!(!valid(std::slice::from_ref(&a), "A", "2"));
    assert!(!valid(&[a.clone(), a], "A", "1"));
    assert!(!valid(&[], "A", "1"));
}

#[test]
fn queued_and_failed_windows_never_follow_replacement() {
    let mut screens = Screens::default();
    let paths = super::tools::Paths::default();
    screens.enqueue("A", "1", &paths);
    screens.enqueue("A", "1", &paths);
    assert_eq!(screens.queue.len(), 1);
    screens
        .failed
        .insert("B".into(), ("2".into(), "error".into()));
    screens.prune(&[serde_json::json!({"serial":"A","transport":"3","status":"ready"})]);
    assert!(screens.queue.is_empty() && screens.failed.is_empty());
    for i in 0..24 {
        screens.enqueue(&i.to_string(), "1", &paths)
    }
    assert_eq!(screens.queue.len(), 20);
    screens.stop();
    assert!(screens.queue.is_empty());
}

#[test]
fn retry_queue_only_includes_selected_failures_on_same_transport() {
    let mut windows = Screens::default();
    for s in ["a", "b", "c"] {
        windows
            .failed
            .insert(s.into(), ("1".into(), "error".into()));
    }
    let selected = BTreeMap::from([
        ("a".into(), "1".into()),
        ("b".into(), "2".into()),
        ("d".into(), "3".into()),
    ]);
    windows.retry_failed(&selected, &Default::default());
    assert_eq!(windows.queue.len(), 1);
    assert_eq!(windows.queue[0].0, "a");
    assert_eq!(windows.failed.len(), 2);
}

type Targets = BTreeMap<String, String>;
#[derive(Default)]
pub(super) struct UsbTable {
    checked: Targets,
    focused: Option<(String, String)>,
    frozen: Option<Vec<Value>>,
    waiting: bool,
}
impl UsbTable {
    fn reconcile(&mut self, rows: &[Value]) {
        self.checked
            .retain(|s, t| super::park_selection::valid(rows, s, t));
        if self
            .focused
            .as_ref()
            .is_some_and(|(s, t)| !super::park_selection::valid(rows, s, t))
        {
            self.focused = None;
        }
    }
    pub(super) fn show(&mut self, ui: &mut egui::Ui, park: &mut super::Park, allowed: bool) {
        if self.waiting && park.pending.is_none() {
            if self.frozen.is_some() {
                self.frozen = Some(park.rows.clone());
            }
            self.waiting = false;
        }
        self.reconcile(&park.rows);
        let mut auto = self.frozen.is_none();
        let mut refresh = false;
        ui.horizontal_wrapped(|ui| {
            refresh = ui
                .add_enabled(park.pending.is_none(), egui::Button::new("Обновить"))
                .clicked();
            if ui.checkbox(&mut auto, "Автообновление").changed() {
                self.frozen = (!auto).then(|| park.rows.clone());
            }
        });
        if refresh {
            park.refresh(ui.ctx());
            self.waiting = true;
        }
        if self.waiting {
            ui.spinner();
        }
        let rows = self.frozen.as_deref().unwrap_or(&park.rows);
        let paths = &park.tools.paths;
        let windows = &mut park.screens;
        let live = auto
            && park.error.is_none()
            && park
                .updated
                .is_some_and(|t| t.elapsed() < Duration::from_secs(5));
        let can_open = live && allowed && paths.scrcpy.is_some();
        let ready = rows
            .iter()
            .filter(|r| {
                super::park_selection::valid(rows, field(r, "serial"), field(r, "transport"))
            })
            .count();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    can_open && !self.checked.is_empty(),
                    egui::Button::new("Открыть выбранные USB"),
                )
                .clicked()
            {
                windows.message.clear();
                for (s, t) in &self.checked {
                    windows.enqueue(s, t, paths);
                }
            }
            if ui
                .add_enabled(
                    allowed && windows.has_windows(),
                    egui::Button::new("Закрыть все окна"),
                )
                .clicked()
            {
                windows.stop();
            }
            if ui
                .add_enabled(
                    can_open && !windows.failed.is_empty(),
                    egui::Button::new("Повторить сбои"),
                )
                .clicked()
            {
                let failed = windows
                    .failed
                    .iter()
                    .filter(|(s, (t, _))| super::park_selection::valid(rows, s, t))
                    .map(|(s, (t, _))| (s.clone(), t.clone()))
                    .collect();
                windows.retry_failed(&failed, paths);
            }
        });
        ui.label(format!(
            "USB · записей {} · готовы {} · выбрано {} · открыто окон {}",
            rows.len(),
            ready,
            self.checked.len(),
            windows.running_count()
        ));
        if !auto {
            ui.weak("Список на паузе. Для открытия окон включите автообновление. Контроль отключений продолжается.");
        } else if park.error.is_some() {
            ui.colored_label(
                crate::chrome::colors().warning,
                "Нет актуального списка ADB.",
            );
        } else if rows.is_empty() {
            ui.weak("Нет подключённых устройств. Проверьте кабель и отладку по USB.");
        } else if allowed && paths.scrcpy.is_none() {
            ui.weak("Укажите путь к scrcpy в настройках.");
        }
        if !windows.message.is_empty() {
            ui.label(&windows.message);
        }
        let mut action = None;
        egui::ScrollArea::both()
            .max_height((ui.available_height() - 58.).max(95.))
            .show(ui, |ui| {
                egui::Grid::new("usb_device_table")
                    .striped(true)
                    .spacing([12., 8.])
                    .show(ui, |ui| {
                        for label in [
                            "Выбор",
                            "Серийный номер / ID",
                            "Модель",
                            "Тип подключения",
                            "Состояние",
                            "scrcpy",
                        ] {
                            ui.strong(label);
                        }
                        ui.end_row();
                        for (i, row) in rows.iter().enumerate() {
                            let s = field(row, "serial");
                            let t = field(row, "transport");
                            let valid = super::park_selection::valid(rows, s, t);
                            let target = (s.to_owned(), t.to_owned());
                            let mut checked = self.checked.get(s).is_some_and(|id| id == t);
                            let active = windows.active(s, t);
                            let failed = windows.failed.get(s).is_some_and(|(id, _)| id == t);
                            ui.push_id(("usb_check", s, t, i), |ui| {
                                if ui
                                    .add_enabled(
                                        live && valid,
                                        egui::Checkbox::without_text(&mut checked),
                                    )
                                    .changed()
                                {
                                    if checked {
                                        self.checked.insert(s.into(), t.into());
                                    } else {
                                        self.checked.remove(s);
                                    }
                                }
                            });
                            let resp = ui
                                .push_id((s, t, i), |ui| {
                                    ui.selectable_label(self.focused.as_ref() == Some(&target), s)
                                })
                                .inner;
                            if resp.clicked() {
                                self.focused = (live && valid).then(|| target.clone());
                            }
                            if resp.double_clicked()
                                && live
                                && valid
                                && allowed
                                && (active || can_open)
                            {
                                action = Some((target.clone(), active));
                            }
                            resp.context_menu(|ui| {
                                for (title, stop, enabled) in [
                                    ("Запустить окно scrcpy", false, can_open && valid && !active),
                                    ("Закрыть окно scrcpy", true, allowed && active),
                                    ("Повторить запуск", false, can_open && valid && failed),
                                ] {
                                    if ui.add_enabled(enabled, egui::Button::new(title)).clicked() {
                                        action = Some((target.clone(), stop));
                                        ui.close();
                                    }
                                }
                                if ui.button("Скопировать серийный номер").clicked()
                                {
                                    ui.ctx().copy_text(s.to_owned());
                                    ui.close();
                                }
                            });
                            ui.label(field(row, "model"));
                            ui.label(if s.starts_with("emulator-") {
                                "Эмулятор"
                            } else if s.contains(':') {
                                "Сеть"
                            } else if row["usb"].as_str().is_some() {
                                "USB"
                            } else {
                                "Не подтверждён"
                            })
                            .on_hover_text(format!(
                                "{} · ID {}",
                                field(row, "usb"),
                                t
                            ));
                            ui.label(match field(row, "status") {
                                "ready" if valid => "Готов",
                                "offline" => "Офлайн",
                                "unauthorized" => "Нужен доступ",
                                "conflict" | "ready" => "Конфликт",
                                _ => "Недоступен",
                            })
                            .on_hover_text(field(row, "state"));
                            ui.label(if active {
                                if windows.jobs.get(s).is_some_and(|j| j.running) {
                                    "Открыто"
                                } else {
                                    "Запуск…"
                                }
                            } else if failed {
                                "Сбой"
                            } else {
                                "—"
                            });
                            ui.end_row();
                        }
                    });
            });
        ui.horizontal_wrapped(|ui| {
            let active = self
                .focused
                .as_ref()
                .is_some_and(|(s, t)| windows.active(s, t));
            for (label, stop, enabled) in [
                ("Открыть окно", false, can_open && !active),
                ("Закрыть окно", true, allowed && active),
            ] {
                if ui
                    .add_enabled(enabled && self.focused.is_some(), egui::Button::new(label))
                    .clicked()
                {
                    action = self.focused.clone().map(|target| (target, stop));
                }
            }
            ui.weak("Двойной щелчок по номеру открывает или закрывает окно scrcpy");
        });
        if let Some(((s, t), stop)) = action {
            if stop {
                windows.stop_one(&s, &t);
            } else if can_open && super::park_selection::valid(rows, &s, &t) {
                windows.enqueue(&s, &t, paths);
            }
        }
    }
}
fn field<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or("—")
}
impl Screens {
    pub(super) fn active(&self, s: &str, t: &str) -> bool {
        self.jobs.get(s).is_some_and(|j| j.tid == t)
            || self
                .queue
                .iter()
                .any(|(serial, tid, _)| serial == s && tid == t)
    }
    pub(super) fn has_selected(
        &self,
        selected: &BTreeMap<String, String>,
        visible: &BTreeMap<String, String>,
    ) -> bool {
        selected
            .iter()
            .any(|(s, t)| visible.get(s) == Some(t) && self.active(s, t))
    }
    pub(super) fn stop_selected(
        &mut self,
        selected: &BTreeMap<String, String>,
        visible: &BTreeMap<String, String>,
    ) {
        for (s, t) in selected {
            if visible.get(s) == Some(t) {
                self.stop_one(s, t);
            }
        }
    }
    pub(super) fn stop_one(&mut self, s: &str, t: &str) {
        self.queue
            .retain(|(serial, tid, _)| serial != s || tid != t);
        if let Some(job) = self.jobs.get(s).filter(|j| j.tid == t) {
            let _ = job.stop.send(());
        }
    }
}

#[test]
fn usb_table_forgets_selection_on_disconnect_conflict_or_reconnect() {
    let a = serde_json::json!({"serial":"A","transport":"1","usb":"1","status":"ready"});
    let b = serde_json::json!({"serial":"B","transport":"2","usb":"2","status":"ready"});
    for other in [
        vec![],
        vec![a.clone(), a.clone()],
        vec![serde_json::json!({"serial":"A","transport":"3","usb":"1","status":"ready"})],
        vec![
            a.clone(),
            serde_json::json!({"serial":"C","transport":"1","usb":"3","status":"ready"}),
        ],
    ] {
        let mut table = UsbTable {
            checked: Targets::from([("A".into(), "1".into()), ("B".into(), "2".into())]),
            focused: Some(("A".into(), "1".into())),
            frozen: Some(vec![a.clone(), b.clone()]),
            waiting: false,
        };
        let mut rows = other;
        rows.push(b.clone());
        table.reconcile(&rows);
        table.reconcile(&[a.clone(), b.clone()]);
        assert_eq!(table.checked, Targets::from([("B".into(), "2".into())]));
        assert!(table.focused.is_none());
    }
}
#[test]
fn stop_single_window_only_affects_current_transport() {
    let mut windows = Screens::default();
    for (s, t) in [("A", "1"), ("B", "2")] {
        windows.enqueue(s, t, &Default::default());
    }
    windows.stop_one("A", "2");
    assert!(windows.active("A", "1"));
    windows.stop_one("A", "1");
    assert!(!windows.active("A", "1"));
    assert!(windows.active("B", "2"));
}
#[test]
fn window_queue_drops_unverified_usb_and_reused_transport() {
    let mut windows = Screens::default();
    windows.enqueue("A", "1", &Default::default());
    windows.enqueue("B", "2", &Default::default());
    windows.prune(&[
        serde_json::json!({"serial":"A","transport":"1","status":"ready"}),
        serde_json::json!({"serial":"B","transport":"2","usb":"2","status":"ready"}),
        serde_json::json!({"serial":"C","transport":"2","usb":"3","status":"ready"}),
    ]);
    assert!(!windows.has_windows());
}

#[test]
fn park_close_ignores_filtered_unchecked_and_replaced_windows() {
    let mut windows = Screens::default();
    for (s, t) in [("A", "1"), ("B", "2"), ("C", "3"), ("D", "4")] {
        windows.enqueue(s, t, &Default::default());
    }
    let selection = BTreeMap::from([
        ("A".into(), "1".into()),
        ("B".into(), "2".into()),
        ("D".into(), "4".into()),
    ]);
    let visible = BTreeMap::from([
        ("A".into(), "1".into()),
        ("C".into(), "3".into()),
        ("D".into(), "5".into()),
    ]);
    assert!(windows.has_selected(&selection, &visible));
    windows.stop_selected(&selection, &visible);
    assert!(!windows.has_selected(&selection, &visible));
    assert!(!windows.active("A", "1"));
    assert!(windows.active("B", "2") && windows.active("C", "3") && windows.active("D", "4"));
    assert!(!windows.fits(&[("D".into(), "5".into())]));
}
