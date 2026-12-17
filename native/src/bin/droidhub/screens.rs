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
    stop: mpsc::Receiver<()>,
    ready: mpsc::Sender<()>,
) -> Result<(), String> {
    let lease = input::claim(&super::history::storage_dir().join("device-input"), serial)?;
    let session = Session::open()?;
    Device::new(serial, tid).read("transport", &Value::Null)?;
    session.check()?;
    if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        return Ok(());
    }
    let mut cmd = Command::new(
        paths
            .scrcpy
            .ok_or("Укажите путь к scrcpy в диагностике USB")?,
    );
    super::tools::local(&mut cmd);
    if let Some(adb) = paths.adb {
        cmd.env("ADB", adb);
    }
    let child = cmd
        .args(["-s", serial, "--max-size=720", "--no-audio"])
        .arg(format!("--window-title=DroidHub · {serial}"))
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
    let mut matches = rows.iter().filter(|row| row["serial"] == serial);
    matches
        .next()
        .is_some_and(|row| row["status"] == "ready" && row["transport"] == tid)
        && matches.next().is_none()
}
impl Screens {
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
    pub fn poll(&mut self, rows: &[Value]) {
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
        while self.jobs.values().filter(|j| !j.running).count() < 2 {
            let Some((serial, tid, paths)) = self.queue.pop_front() else {
                break;
            };
            let (tx, rx) = mpsc::channel();
            let (ready, notify) = mpsc::channel();
            let (device, transport) = (serial.clone(), tid.clone());
            let handle = thread::spawn(move || run(paths, &device, &transport, rx, ready));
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
            ui.colored_label(egui::Color32::LIGHT_RED, &self.message);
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
                        ui.colored_label(egui::Color32::LIGHT_RED, error);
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
    let a = serde_json::json!({"serial":"A","transport":"1","status":"ready"});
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
