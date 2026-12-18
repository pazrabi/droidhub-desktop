use droidhub_core::monitor;
use eframe::egui;
use std::{
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn path() -> PathBuf {
    super::history::storage_dir().join("native-inventory.json")
}
fn start() -> io::Result<()> {
    let file = path();
    std::fs::create_dir_all(file.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    if monitor::running(&file)? {
        return Ok(());
    }
    let mut command = Command::new(std::env::current_exe()?);
    super::tools::local(&mut command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .arg("--local-monitor")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if child.try_wait()?.is_some() {
            return Err(io::Error::other(
                "Монитор не запустился. Проверьте файл снимка и права на папку.",
            ));
        }
        if monitor::running(&file)? {
            thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(io::ErrorKind::TimedOut.into())
}

#[derive(Default)]
pub struct Background {
    #[cfg(any(windows, target_os = "macos"))]
    login: Option<io::Result<bool>>,
    #[cfg(windows)]
    service: service::Panel,
    job: Option<thread::JoinHandle<io::Result<()>>>,
    error: Option<String>,
    last: Option<Instant>,
    state: Option<io::Result<Option<usize>>>,
}
fn status(file: &Path) -> io::Result<Option<usize>> {
    if !monitor::running(file)? {
        return Ok(None);
    }
    Ok(Some(
        monitor::read(file, false)?
            .as_array()
            .ok_or(io::ErrorKind::InvalidData)?
            .len(),
    ))
}
impl Background {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        ui.collapsing("Фоновый монитор USB", |ui| self.controls(ui));
        #[cfg(windows)]
        self.service.show(ui);
    }
    fn controls(&mut self, ui: &mut egui::Ui) {
        #[cfg(any(windows, target_os = "macos"))]
        self.login_control(ui);
        ui.weak("Продолжает опрос после закрытия окна. Сохраняет локальный список с серийными номерами. Команды на телефоны не отправляет.");
        let file = path();
        ui.monospace(file.display().to_string());
        if self.job.as_ref().is_some_and(|job| job.is_finished()) {
            self.error = self
                .job
                .take()
                .unwrap()
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("Сбой фоновой задачи")))
                .err()
                .map(|e| e.to_string());
            self.last = None;
        }
        if self.job.is_some() {
            ui.spinner();
            ui.ctx().request_repaint_after(Duration::from_millis(150));
            return;
        }
        if self
            .last
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
        {
            self.state = Some(status(&file));
            self.last = Some(Instant::now());
        }
        ui.ctx().request_repaint_after(Duration::from_secs(2));
        if let Some(e) = &self.error {
            ui.colored_label(crate::chrome::colors().error, e);
        }
        let active = match &self.state {
            Some(Ok(None)) => {
                ui.label("Монитор остановлен");
                false
            }
            Some(Ok(Some(n))) => {
                ui.label(format!("Монитор работает · устройств {n}"));
                true
            }
            _ => {
                ui.label("Нет свежего снимка. Проверьте ADB и доступ к файлу.");
                true
            }
        };
        if ui
            .button(if active {
                "Остановить монитор"
            } else {
                "Запустить монитор"
            })
            .clicked()
        {
            self.error = None;
            self.job = Some(thread::spawn(move || {
                if active {
                    monitor::stop(&file, false)
                } else {
                    start()
                }
            }));
        }
    }
}

#[cfg(any(test, windows, target_os = "macos"))]
fn login_choice(root: &Path, change: Option<bool>) -> io::Result<bool> {
    use std::{fs, io::Write};
    const RECORD: &[u8] = b"droidhub.local-inventory.login.v1\n";
    let path = root.join("native-inventory.login");
    let enabled = match fs::symlink_metadata(&path) {
        Ok(meta)
            if meta.is_file()
                && meta.len() == RECORD.len() as u64
                && fs::read(&path)? == RECORD =>
        {
            true
        }
        Ok(_) => {
            return Err(io::Error::other(
                "Файл разрешения монитора повреждён или занят.",
            ))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(err) => return Err(err),
    };
    match change {
        Some(true) if !enabled => {
            fs::create_dir_all(root)?;
            let mut tmp = tempfile::NamedTempFile::new_in(root)?;
            tmp.write_all(RECORD)?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(path).map_err(|e| e.error)?;
        }
        Some(false) if enabled => fs::remove_file(path)?,
        _ => {}
    }
    Ok(change.unwrap_or(enabled))
}

#[cfg(any(windows, target_os = "macos"))]
impl Background {
    pub fn resume_login(&mut self) {
        match login_choice(&super::history::storage_dir(), None) {
            Ok(true) => self.job = Some(thread::spawn(start)),
            Ok(false) => {}
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn login_control(&mut self, ui: &mut egui::Ui) {
        let root = super::history::storage_dir();
        if self
            .last
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
        {
            self.login = Some(login_choice(&root, None));
        }
        match &self.login {
            Some(Ok(enabled)) => {
                let mut value = *enabled;
                if ui
                    .checkbox(&mut value, "Запускать локальный монитор USB при входе")
                    .changed()
                {
                    self.login = Some(login_choice(&root, Some(value)));
                }
                ui.weak("Требуется «Открывать DroidHub при входе». Список USB сохраняется на этом компьютере. Остановка монитора сохраняет настройку следующего входа.");
            }
            Some(Err(_)) => {
                ui.colored_label(
                    crate::chrome::colors().error,
                    "Не удалось проверить разрешение запуска монитора.",
                );
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn login_is_opt_in_idempotent_and_independent_of_other_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("папка профиля");
        assert!(!login_choice(&root, None).unwrap());
        assert!(!root.exists());
        for v in [true, true, false, false, true] {
            assert_eq!(login_choice(&root, Some(v)).unwrap(), v);
            assert_eq!(login_choice(&root, None).unwrap(), v);
        }
        let other = root.join("schedule-login.json");
        std::fs::write(&other, b"other").unwrap();
        assert!(!login_choice(&root, Some(false)).unwrap());
        assert_eq!(std::fs::read(other).unwrap(), b"other");
    }
    #[test]
    fn foreign_file_is_never_permission_to_start() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("native-inventory.login");
        std::fs::write(&file, b"unexpected").unwrap();
        for action in [None, Some(true), Some(false)] {
            assert!(login_choice(tmp.path(), action).is_err());
            assert_eq!(std::fs::read(&file).unwrap(), b"unexpected");
        }
    }
}

#[cfg(windows)]
#[path = "inventory_service.rs"]
mod service;
