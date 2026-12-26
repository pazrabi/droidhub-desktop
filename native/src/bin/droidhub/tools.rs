use eframe::egui;
use std::{
    io,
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
fn bundle_dir(exe: &Path) -> Option<PathBuf> {
    let bin = exe.parent()?;
    let contents = bin.parent()?;
    if bin.file_name()? != "MacOS" || contents.file_name()? != "Contents" {
        return None;
    }
    Some(contents.join("Resources/tools"))
}

fn bundled() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    bundle_dir(&std::env::current_exe().ok()?).filter(|d| d.is_dir())
}

// Only the app's own adb can run without a button press. PATH and manual
// overrides are still available for launching from the settings panel.
pub(super) struct StartupAdb(PathBuf);

impl StartupAdb {
    fn selected(dir: &Path, selected: Option<&Path>) -> Option<Self> {
        let adb = dir.join("adb");
        (selected == Some(adb.as_path())).then_some(Self(adb))
    }

    fn start(self) -> bool {
        let Some(root) = self.0.ancestors().nth(4) else {
            return false;
        };
        droidhub_core::verify_package::verify(root, true).is_ok() && start(&self.0)
    }
}

pub(super) fn scan_local(adb: Option<StartupAdb>) -> io::Result<Vec<serde_json::Value>> {
    scan_or_start(
        || droidhub_core::scan(false),
        || adb.is_some_and(StartupAdb::start),
    )
}

fn scan_or_start<T>(
    mut scan: impl FnMut() -> io::Result<T>,
    launch: impl FnOnce() -> bool,
) -> io::Result<T> {
    match scan() {
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused && launch() => scan(),
        result => result,
    }
}

pub(super) fn configure_scrcpy(cmd: &mut Command, path: &Path) -> Result<(), &'static str> {
    if let Some(dir) = bundled().filter(|dir| dir.join("scrcpy") == path) {
        let server = dir.join("scrcpy-server");
        if !droidhub_core::usb::inspector::verified_server(&server) {
            return Err("Повреждён встроенный scrcpy-server");
        }
        cmd.env("SCRCPY_SERVER_PATH", server);
    }
    Ok(())
}

// Check the same resolution used by Finder without opening the GUI or contacting ADB.
pub(super) fn check_bundled() -> Result<(), &'static str> {
    let dir = bundled().ok_or("Нет встроенных инструментов")?;
    let paths = Tools::default().paths;
    let adb = dir.join("adb");
    let scrcpy = dir.join("scrcpy");
    let decoder = decoder_path(&std::env::var("DROIDHUB_FFMPEG_PATH").unwrap_or_default())?;
    let inspector = inspector_files().ok_or("Нет сервера")?;
    if paths.adb.as_ref() != Some(&adb)
        || paths.scrcpy.as_ref() != Some(&scrcpy)
        || decoder != dir.join("ffmpeg")
        || inspector.server != dir.join("scrcpy-server")
    {
        return Err("Выбраны внешние инструменты");
    }
    configure_scrcpy(&mut Command::new(&scrcpy), &scrcpy)?;
    droidhub_core::verify_package::verify(dir.ancestors().nth(3).ok_or("Неверный пакет")?, false)
        .map_err(|_| "Не удалось подтвердить пакет")?;
    Ok(())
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
    if let Some(dir) = bundled() {
        let path = dir.join(name);
        return resolve(
            name,
            path.to_str()
                .ok_or("Путь к приложению должен быть в UTF-8.")?,
        );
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
    // A manual launch or another app may have started ADB during verification.
    // A different version's start-server can shut down a working daemon.
    static START: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let Ok(_guard) = START.lock() else {
        return false;
    };
    match droidhub_core::scan(false) {
        Ok(_) => return true,
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {}
        Err(_) => return false,
    }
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
    inspector: InspectorSetup,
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
            inspector: InspectorSetup::default(),
            pending: None,
            versions: Versions::new(),
            checking: None,
        }
    }
}
impl Tools {
    pub(super) fn bundled_adb(&self) -> Option<StartupAdb> {
        StartupAdb::selected(&bundled()?, self.paths.adb.as_deref())
    }

    pub(super) fn save_paths(&mut self, adb: String, scrcpy: String) -> Result<(), &'static str> {
        let paths = Paths {
            adb: resolve("adb", &adb)?,
            scrcpy: resolve("scrcpy", &scrcpy)?,
        };
        self.status = match (paths.adb.is_some(), paths.scrcpy.is_some()) {
            (true, true) => "До выхода · ADB найден, scrcpy найден",
            (true, false) => "До выхода · ADB найден, scrcpy не найден",
            (false, true) => "До выхода · ADB не найден, scrcpy найден",
            _ => "До выхода · ADB не найден, scrcpy не найден",
        };
        self.adb = adb;
        self.scrcpy = scrcpy;
        self.paths = paths;
        self.inspector.result = None;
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
                    ui.label(format!("{name}"));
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
                        egui::Button::new("Применить до выхода"),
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
fn startup_requires_the_selected_bundled_adb_and_a_verified_app() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("DroidHub.app/Contents/Resources/tools");
    let external = tmp.path().join("platform-tools/adb");
    assert!(StartupAdb::selected(&dir, None).is_none());
    assert!(StartupAdb::selected(&dir, Some(&external)).is_none());
    let adb = StartupAdb::selected(&dir, Some(&dir.join("adb"))).unwrap();
    assert!(!adb.start());
    assert!(super::Park::default().startup_adb.is_none());
}

#[test]
fn startup_never_replaces_a_responding_or_busy_server() {
    let unexpected = || panic!("existing server must be left alone");
    for count in [0, 1] {
        assert_eq!(scan_or_start(|| Ok(count), unexpected).unwrap(), count);
    }
    for kind in [
        io::ErrorKind::TimedOut,
        io::ErrorKind::InvalidData,
        io::ErrorKind::ConnectionReset,
        io::ErrorKind::PermissionDenied,
    ] {
        let error = scan_or_start(|| Err::<(), _>(kind.into()), unexpected).unwrap_err();
        assert_eq!(error.kind(), kind);
    }
}

#[test]
fn startup_retries_the_inventory_once_after_a_successful_launch() {
    let refused = io::ErrorKind::ConnectionRefused;
    for (started, ready) in [(true, true), (true, false), (false, false)] {
        let mut scans = 0;
        let mut launched = false;
        let result = scan_or_start(
            || {
                scans += 1;
                if scans > 1 && ready {
                    Ok("device")
                } else {
                    Err(refused.into())
                }
            },
            || {
                launched = true;
                started
            },
        );
        assert!(launched);
        assert_eq!(scans, if started { 2 } else { 1 });
        if ready {
            assert_eq!(result.unwrap(), "device");
        } else {
            assert_eq!(result.unwrap_err().kind(), refused);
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

// Process setting, captured once for each new single-device video stream.
#[derive(Clone)]
pub(super) struct InspectorFiles {
    pub server: PathBuf,
    pub decoder: Option<PathBuf>,
}

static INSPECTOR: std::sync::LazyLock<std::sync::RwLock<Option<InspectorFiles>>> =
    std::sync::LazyLock::new(|| {
        let config = std::env::var_os("DROIDHUB_INSPECTOR_SERVER")
            .map(PathBuf::from)
            .or_else(|| bundled().map(|dir| dir.join("scrcpy-server")))
            .map(|server| InspectorFiles {
                server,
                decoder: None,
            });
        std::sync::RwLock::new(config)
    });

pub(super) fn inspector_files() -> Option<InspectorFiles> {
    INSPECTOR.read().ok()?.clone()
}

pub(super) fn decoder_path(input: &str) -> Result<PathBuf, &'static str> {
    let file =
        resolve("ffmpeg", input)?.ok_or("FFmpeg не найден. Укажите полный путь к программе.")?;
    // The automatic search also needs to check executable permissions.
    resolve(
        "ffmpeg",
        file.to_str().ok_or("Путь FFmpeg должен быть в UTF-8.")?,
    )?
    .ok_or("FFmpeg недоступен.")
}

fn candidates(
    scrcpy: Option<&Path>,
    resources: Option<&Path>,
    installed: Option<&Path>,
) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in [scrcpy.and_then(Path::parent), resources, installed]
        .into_iter()
        .flatten()
        .filter(|d| d.is_absolute())
    {
        for name in ["scrcpy-server", "scrcpy-server.jar"] {
            let path = dir.join(name);
            if !files.contains(&path) {
                files.push(path);
            }
        }
    }
    files
}

fn find_server(scrcpy: Option<&Path>, custom: &str) -> Result<PathBuf, &'static str> {
    use droidhub_core::usb::inspector::verified_server;
    if !custom.trim().is_empty() {
        let path = Path::new(custom.trim());
        if !path.is_absolute() {
            return Err("Укажите полный путь к scrcpy-server.");
        }
        if !verified_server(path) {
            return Err(
                "Не удалось подтвердить файл scrcpy-server 5.0.1. Проверьте путь и версию.",
            );
        }
        return Ok(path.into());
    }
    if let Some(dir) = bundled() {
        return find_server(
            None,
            dir.join("scrcpy-server")
                .to_str()
                .ok_or("Некорректный путь")?,
        );
    }
    let exe = std::env::current_exe().ok();
    let tools = exe.as_deref().and_then(Path::parent).map(|p| {
        if cfg!(target_os = "macos") {
            p.join("../Resources/tools")
        } else {
            p.join("tools")
        }
    });
    let installed = if cfg!(target_os = "macos") {
        std::env::home_dir().map(|p| p.join("Applications/DroidHub.app/Contents/Resources/tools"))
    } else {
        None
    };
    candidates(scrcpy, tools.as_deref(), installed.as_deref())
        .into_iter()
        .find(|p| verified_server(p))
        .ok_or("Не найден проверенный scrcpy-server 5.0.1. Укажите файл вручную.")
}

struct InspectorSetup {
    custom: String,
    ffmpeg: String,
    result: Option<Result<InspectorFiles, &'static str>>,
}

impl Default for InspectorSetup {
    fn default() -> Self {
        Self {
            custom: std::env::var("DROIDHUB_INSPECTOR_SERVER").unwrap_or_default(),
            ffmpeg: std::env::var("DROIDHUB_FFMPEG_PATH").unwrap_or_default(),
            result: None,
        }
    }
}

impl Tools {
    pub(super) fn inspector_panel(&mut self, ui: &mut egui::Ui) {
        let active = inspector_files();
        let caption = if active.is_some() {
            "Встроенный экран · scrcpy включён"
        } else {
            "Встроенный экран · настроить scrcpy"
        };
        egui::CollapsingHeader::new(caption).id_salt("inspector-config").show(ui,|ui|{
            ui.weak("Unicode, копирование и прокрутка. Настройка действует до выхода. Открытые экраны нужно перезапустить.");
            if let Some(files)=active.as_ref(){ui.label(format!("Выбран сервер {}",files.server.display()));}
            let setup=&mut self.inspector;
            for (name,input) in [("scrcpy-server 5.0.1 или .jar",&mut setup.custom),("FFmpeg",&mut setup.ffmpeg)] {
                ui.label(name);
                if ui.add(egui::TextEdit::singleline(input).desired_width(f32::INFINITY).hint_text("Полный путь или пусто для автопоиска")).changed(){
                    setup.result=None;
                }
            }
            ui.horizontal_wrapped(|ui|{
                if ui.button("Проверить файлы").clicked(){
                    setup.result=Some(find_server(self.paths.scrcpy.as_deref(),&setup.custom).and_then(|server|{
                        Ok(InspectorFiles {server,decoder:Some(decoder_path(&setup.ffmpeg)?)})
                    }));
                }
                if let Some(Ok(files))=&setup.result {
                    if ui.button("Включить scrcpy").clicked(){
                        if let Ok(mut current)=INSPECTOR.write(){*current=Some(files.clone());}
                    }
                }
                if active.is_some() && ui.button("Отключить scrcpy").clicked(){
                    if let Ok(mut current)=INSPECTOR.write(){*current=None;}
                }
            });
            match &setup.result{
                Some(Ok(files))=>{
                    ui.label(format!("SHA-256 scrcpy-server 5.0.1 подтверждён · {}",files.server.display()));
                    if let Some(path)=&files.decoder{ui.label(format!("FFmpeg · {}",path.display()));}
                }
                Some(Err(message))=>{ui.colored_label(crate::chrome::colors().error,*message);}
                _=>{}
            }
        });
    }
}
#[test]
fn inspector_decoder_requires_existing_executable() {
    assert!(decoder_path("relative").is_err());
    let path = std::env::current_exe().unwrap();
    assert_eq!(decoder_path(path.to_str().unwrap()).unwrap(), path);
    #[cfg(unix)]
    {
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(decoder_path(file.path().to_str().unwrap()).is_err());
    }
}

#[test]
fn inspector_search_prioritizes_siblings_and_explicit_paths_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let exe = root.join("scrcpy");
    let list = candidates(Some(&exe), Some(root), Some(Path::new("relative")));
    assert_eq!(
        list,
        [root.join("scrcpy-server"), root.join("scrcpy-server.jar")]
    );
    assert!(find_server(Some(&exe), "relative").is_err());
    std::fs::write(&list[0], b"bad").unwrap();
    assert!(find_server(None, list[0].to_str().unwrap()).is_err());
}

#[test]
#[ignore = "requires an official local scrcpy-server 5.0.1 and FFmpeg"]
fn inspector_checks_installed_files_offline() {
    let path = PathBuf::from(std::env::var_os("DROIDHUB_TEST_INSPECTOR_SERVER").unwrap());
    assert_eq!(find_server(None, path.to_str().unwrap()).unwrap(), path);
    let sibling = path.with_file_name("scrcpy");
    assert_eq!(find_server(Some(&sibling), "").unwrap(), path);
    let ffmpeg = std::env::var("DROIDHUB_TEST_FFMPEG").unwrap();
    assert_eq!(decoder_path(&ffmpeg).unwrap(), PathBuf::from(ffmpeg));
    let dir = tempfile::tempdir().unwrap();
    let jar = dir.path().join("scrcpy-server.jar");
    std::fs::copy(&path, &jar).unwrap();
    assert!(droidhub_core::usb::inspector::verified_server(&jar));
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&jar)
        .unwrap()
        .write_all(&[0])
        .unwrap();
    assert!(!droidhub_core::usb::inspector::verified_server(&jar));
}

#[test]
fn bundle_paths_follow_moved_app_only() {
    let root = std::env::temp_dir().join("Новая папка/Телефоны.app/Contents");
    assert_eq!(
        bundle_dir(&root.join("MacOS/droidhub")),
        Some(root.join("Resources/tools"))
    );
    assert!(bundle_dir(&root.join("debug/droidhub")).is_none());
    assert!(bundle_dir(Path::new("target/MacOS/droidhub")).is_none());
}
