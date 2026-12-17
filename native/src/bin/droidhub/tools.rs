use eframe::egui;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
#[derive(Clone, Default)]
pub struct Paths {
    pub adb: Option<PathBuf>,
    pub scrcpy: Option<PathBuf>,
}
pub(super) fn resolve(name: &str, input: &str) -> Result<Option<PathBuf>, &'static str> {
    if !input.trim().is_empty() {
        let path = Path::new(input.trim());
        if !path.is_absolute() || !path.is_file() {
            return Err("Укажите полный путь к существующему файлу");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if path
                .metadata()
                .map_err(|_| "Файл недоступен")?
                .permissions()
                .mode()
                & 0o111
                == 0
            {
                return Err("Файл не является исполняемым");
            }
        }
        #[cfg(windows)]
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Err("Укажите исполняемый файл .exe");
        }
        return Ok(Some(path.into()));
    }
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let mut dirs: Vec<_> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    if cfg!(target_os = "macos") {
        dirs.extend([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ]);
        if let Some(home) = std::env::home_dir() {
            dirs.push(home.join("Library/Android/sdk/platform-tools"))
        }
    }
    if let Some(sdk) = std::env::var_os("ANDROID_HOME") {
        dirs.push(PathBuf::from(sdk).join("platform-tools"))
    }
    Ok(dirs.iter().map(|d| d.join(&file)).find(|p| p.is_file()))
}
pub fn local(cmd: &mut Command) {
    for key in [
        "ADB_SERVER_SOCKET",
        "ANDROID_ADB_SERVER_ADDRESS",
        "ANDROID_ADB_SERVER_PORT",
        "ANDROID_SERIAL",
        "ADB",
    ] {
        cmd.env_remove(key);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
}
fn start(path: &Path) -> bool {
    let mut cmd = Command::new(path);
    local(&mut cmd);
    let Ok(mut child) = cmd
        .args(["-P", "5037", "start-server"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let now = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if now.elapsed() < Duration::from_secs(10) => {
                thread::sleep(Duration::from_millis(100))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}
type Versions = std::collections::BTreeMap<&'static str, String>;
pub struct Tools {
    pub versions: Versions,
    checking: Option<thread::JoinHandle<Versions>>,
    adb: String,
    scrcpy: String,
    pub paths: Paths,
    status: &'static str,
    pending: Option<thread::JoinHandle<bool>>,
}
impl Default for Tools {
    fn default() -> Self {
        let adb = std::env::var("DROIDHUB_ADB_PATH").unwrap_or_default();
        let scrcpy = std::env::var("DROIDHUB_SCRCPY_PATH").unwrap_or_default();
        let paths = Paths {
            adb: resolve("adb", &adb).unwrap_or_default(),
            scrcpy: resolve("scrcpy", &scrcpy).unwrap_or_default(),
        };
        Self {
            adb,
            scrcpy,
            paths,
            status: "",
            pending: None,
            versions: Versions::new(),
            checking: None,
        }
    }
}
impl Tools {
    pub(super) fn save_paths(&mut self, adb: String, scrcpy: String) -> Result<(), &'static str> {
        let paths = Paths {
            adb: resolve("adb", &adb)?,
            scrcpy: resolve("scrcpy", &scrcpy)?,
        };
        self.status = match (paths.adb.is_some(), paths.scrcpy.is_some()) {
            (true, true) => "Сохранено · ADB найден, scrcpy найден",
            (true, false) => "Сохранено · ADB найден, scrcpy не найден",
            (false, true) => "Сохранено · ADB не найден, scrcpy найден",
            _ => "Сохранено · ADB не найден, scrcpy не найден",
        };
        self.adb = adb;
        self.scrcpy = scrcpy;
        self.paths = paths;
        self.versions.clear();
        self.checking = None;
        Ok(())
    }
    pub(super) fn busy(&self) -> bool {
        self.checking.as_ref().is_some_and(|j| !j.is_finished())
            || self.pending.as_ref().is_some_and(|j| !j.is_finished())
    }
    pub fn show(&mut self, ui: &mut egui::Ui) {
        self.panel(ui, false);
    }
    pub(super) fn panel(&mut self, ui: &mut egui::Ui, expanded: bool) {
        if self.pending.as_ref().is_some_and(|j| j.is_finished()) {
            self.status = if self.pending.take().unwrap().join().unwrap_or(false) {
                "ADB запущен. Список обновится автоматически."
            } else {
                "Не удалось запустить ADB"
            };
        }
        egui::CollapsingHeader::new("Пути к утилитам (ADB и scrcpy)")
            .default_open(expanded)
            .show(ui, |ui| {
                ui.weak(
                    "Пустое поле включает автопоиск. Изменения действуют до закрытия приложения.",
                );
                for (name, input, current) in [
                    ("ADB", &mut self.adb, &self.paths.adb),
                    ("scrcpy", &mut self.scrcpy, &self.paths.scrcpy),
                ] {
                    ui.label(format!("Исполняемый файл {name}"));
                    ui.add(egui::TextEdit::singleline(input).desired_width(f32::INFINITY));
                    ui.weak(
                        current
                            .as_ref()
                            .map_or_else(|| "Не найден".into(), |p| p.display().to_string()),
                    );
                }
                if ui
                    .add_enabled(
                        self.checking.is_none() && self.pending.is_none(),
                        egui::Button::new("Сохранить и проверить"),
                    )
                    .clicked()
                {
                    if let Err(e) = self.save_paths(self.adb.clone(), self.scrcpy.clone()) {
                        self.status = e;
                    }
                }
            });
        if self.checking.as_ref().is_some_and(|job| job.is_finished()) {
            self.versions = self.checking.take().unwrap().join().unwrap_or_default();
            self.status = "В отчёт войдут только распознанные версии.";
        }
        if self.checking.is_some() || self.pending.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    self.checking.is_none()
                        && self.pending.is_none()
                        && (self.paths.adb.is_some() || self.paths.scrcpy.is_some()),
                    egui::Button::new("Узнать версии ADB и scrcpy"),
                )
                .clicked()
            {
                self.versions.clear();
                let paths = self.paths.clone();
                self.checking = Some(thread::spawn(move || {
                    [("adb", paths.adb), ("scrcpy", paths.scrcpy)]
                        .into_iter()
                        .filter_map(|(name, path)| Some((name, probe_version(name, &path?)?)))
                        .collect()
                }));
                self.status = "Проверяем версии…";
            }
            for (name, version) in &self.versions {
                ui.label(format!("{name} {version}"));
            }
        });
        if let Some(path) = &self.paths.adb {
            if ui
                .add_enabled(
                    self.pending.is_none() && self.checking.is_none(),
                    egui::Button::new("Запустить локальный ADB"),
                )
                .clicked()
            {
                let p = path.clone();
                self.pending = Some(thread::spawn(move || start(&p)));
                self.status = "Запуск ADB…";
            }
        }
        if !self.status.is_empty() {
            ui.label(self.status);
        }
    }
}
#[test]
fn rejects_missing_and_relative_paths() {
    assert!(resolve("adb", "./adb").is_err());
    assert!(resolve("adb", "/missing-droidhub-tools/no-file").is_err());
    let current = std::env::current_exe().unwrap();
    assert_eq!(
        resolve("adb", current.to_str().unwrap()).unwrap(),
        Some(current)
    );
}

fn numeric_version(name: &str, bytes: &[u8]) -> Option<String> {
    let prefix = match name {
        "adb" => "Android Debug Bridge version ",
        "scrcpy" => "scrcpy ",
        _ => return None,
    };
    let token = std::str::from_utf8(bytes.split(|b| *b == b'\n').next()?)
        .ok()?
        .strip_prefix(prefix)?
        .split_ascii_whitespace()
        .next()?;
    let parts = token.split('.');
    ((2..=3).contains(&parts.clone().count())
        && parts
            .clone()
            .all(|n| (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit())))
    .then(|| token.to_owned())
}

fn probe_version(name: &'static str, path: &Path) -> Option<String> {
    use std::io::Read;
    let mut cmd = Command::new(path);
    local(&mut cmd);
    let mut child = cmd
        .arg(if name == "adb" {
            "version"
        } else {
            "--version"
        })
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let pipe = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if pipe.take(4097).read_to_end(&mut bytes).is_ok() && bytes.len() <= 4096 {
            let _ = tx.send(numeric_version(name, &bytes));
        }
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .ok()
                    .flatten()
            }
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(30)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[test]
fn reports_only_numeric_tool_versions() {
    assert_eq!(
        numeric_version(
            "adb",
            b"Android Debug Bridge version 1.0.41\r\nInstalled as /private/adb"
        )
        .as_deref(),
        Some("1.0.41")
    );
    assert_eq!(
        numeric_version("scrcpy", b"scrcpy 3.2 <https://example.org>").as_deref(),
        Some("3.2")
    );
    for token in [
        "3",
        "1.2.3.4",
        "2.1/private",
        "3..1",
        "1000.0",
        "1.-2",
        "1.2beta",
    ] {
        assert_eq!(
            numeric_version("scrcpy", format!("scrcpy {token}").as_bytes()),
            None
        );
    }
}
#[cfg(unix)]
#[test]
fn runs_only_version_command_and_requires_success() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test tool");
    for (name, arg, line) in [
        ("adb", "version", "Android Debug Bridge version 1.2"),
        ("scrcpy", "--version", "scrcpy 1.2"),
    ] {
        for code in [0, 1] {
            std::fs::write(&path,format!("#!/bin/sh\n[ \"$#\" = 1 ] && [ \"$1\" = {arg} ] || exit 3\necho '{line}'\nexit {code}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(
                probe_version(name, &path).as_deref(),
                (code == 0).then_some("1.2")
            );
        }
    }
}

#[test]
fn invalid_second_path_preserves_both_original_paths() {
    let mut t = Tools::default();
    let exe = std::env::current_exe().unwrap().display().to_string();
    t.save_paths(exe.clone(), exe.clone()).unwrap();
    assert!(t.save_paths(String::new(), "relative".into()).is_err());
    assert_eq!(t.adb, exe);
    assert_eq!(t.scrcpy, exe);
    assert_eq!(t.paths.adb, t.paths.scrcpy);
}
