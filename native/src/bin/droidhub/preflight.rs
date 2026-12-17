//! Run from the Desktop process, using the same local ADB endpoint as Park.
use eframe::egui;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};
type Selection = BTreeMap<String, String>;

#[cfg(unix)]
fn available(dir: &Path) -> Option<u64> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut out = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is terminated, and success initializes out before the read.
    let stats = unsafe {
        if libc::statvfs(path.as_ptr(), out.as_mut_ptr()) != 0 {
            return None;
        }
        out.assume_init()
    };
    (stats.f_bavail as u128 * stats.f_frsize as u128)
        .try_into()
        .ok()
}
#[cfg(windows)]
fn available(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut bytes = 0;
    // SAFETY: path remains alive and the two optional totals are unused.
    let ok = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(bytes)
}

fn workspace(dir: &Path) -> Option<u64> {
    if !dir.is_absolute() || !dir.is_dir() {
        return None;
    }
    let probe = tempfile::NamedTempFile::new_in(dir).ok()?;
    probe.close().ok()?;
    available(dir)
}
fn package(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else {
        return false;
    };
    let suffix = std::env::consts::EXE_SUFFIX;
    let core = dir.join(format!("droidhub-core{suffix}"));
    if !exe.is_file() || !core.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !core
            .metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
        {
            return false;
        }
    }
    true
}
fn report(selected: &Selection, rows: Option<&[Value]>, space: Option<u64>, app: bool) -> Value {
    let (mut usb, mut network, mut emulator, mut duplicates, mut matched) = (0, 0, 0, 0, 0usize);
    for row in rows.unwrap_or_default() {
        let serial = row["serial"].as_str().unwrap_or_default();
        if serial.contains(':') {
            network += 1;
        } else if serial.to_ascii_lowercase().starts_with("emulator-") {
            emulator += 1;
        } else if row["status"] == "conflict" {
            duplicates += 1;
        } else if row["status"] == "ready" {
            usb += 1;
            if selected
                .get(serial)
                .is_some_and(|tid| row["transport"] == tid.as_str())
            {
                matched += 1;
            }
        }
    }
    let status = |ok| if ok { "ok" } else { "fail" };
    let platform = cfg!(any(
        all(target_os = "macos", target_arch = "aarch64"),
        target_os = "windows",
        target_os = "linux"
    ));
    let devices = if rows.is_none() {
        "incomplete"
    } else {
        status(matched == selected.len() && matched > 0)
    };
    let overall = if !app || !platform || space.is_none() {
        "fail"
    } else {
        devices
    };
    let free = space.unwrap_or_default();
    json!({"status":overall,"overall_status":overall,"checks":{"platform":status(platform),"app":status(app),"desktop_pid":"ok","workspace":status(space.is_some()),"devices":devices},
    "counters":{"usb_devices_detected":usb,"network_devices_filtered":network,"emulator_devices_filtered":emulator,"duplicate_devices_filtered":duplicates,"targets_expected":selected.len(),"targets_matched":matched,"workspace_free_bytes":free},
    "workspace_free_bytes":free,"targets_expected":selected.len(),"targets_matched":matched})
}
#[derive(Default)]
pub struct Panel {
    path: String,
    selection: Selection,
    pending: Option<mpsc::Receiver<Value>>,
    result: Option<(Instant, Value)>,
}
impl Panel {
    pub fn show(&mut self, ui: &mut egui::Ui, selected: &Selection) {
        if self.selection != *selected {
            self.pending = None;
            self.result = None;
            self.selection = selected.clone();
        }
        ui.collapsing("Готовность к замеру USB", |ui| {
            self.content(ui, selected)
        });
    }
    fn content(&mut self, ui: &mut egui::Ui, selected: &Selection) {
        ui.label("Выберите телефоны в Парке и укажите папку для журналов. Проверка создаст и удалит временный файл.");
        if ui
            .add_enabled(
                self.pending.is_none(),
                egui::TextEdit::singleline(&mut self.path)
                    .desired_width(f32::INFINITY)
                    .hint_text("Полный путь к существующей папке"),
            )
            .changed()
        {
            self.result = None;
        }
        let dir = PathBuf::from(self.path.trim());
        if ui
            .add_enabled(
                self.pending.is_none() && !selected.is_empty() && dir.is_absolute(),
                egui::Button::new("Проверить готовность"),
            )
            .clicked()
        {
            self.result = None;
            let targets = selected.clone();
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let free = workspace(&dir);
                let app = std::env::current_exe().is_ok_and(|exe| package(&exe));
                let rows = droidhub_core::scan(false).ok();
                let _ = tx.send(report(&targets, rows.as_deref(), free, app));
                ctx.request_repaint();
            });
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(v) => self.result = Some((Instant::now(), v)),
                Err(mpsc::TryRecvError::Empty) => {
                    ui.spinner();
                    return;
                }
                Err(_) => {
                    ui.label("Проверка прервана");
                }
            }
            self.pending = None;
        }
        if let Some((at, v)) = &self.result {
            if at.elapsed() >= Duration::from_secs(30) {
                ui.label("Обновите проверку");
                return;
            }
            ui.strong(match v["status"].as_str() {
                Some("ok") => "Всё готово",
                Some("incomplete") => "ADB недоступен",
                _ => "Проверка не пройдена",
            });
            for (key, name) in [
                ("platform", "Платформа"),
                ("app", "Файлы программы"),
                ("workspace", "Папка журналов"),
                ("devices", "Телефоны и USB-транспорт"),
            ] {
                if v["checks"][key] != "ok" {
                    ui.label(format!("Проверьте · {name}"));
                }
            }
            ui.label(format!(
                "Подтверждено {} из {} · свободно {:.2} ГиБ",
                v["targets_matched"],
                v["targets_expected"],
                v["workspace_free_bytes"].as_f64().unwrap_or_default() / 1073741824.
            ));
            if ui.button("Копировать отчёт без идентификаторов").clicked()
            {
                ui.ctx().copy_text(v.to_string());
            }
        }
    }
}
#[test]
fn rejects_changed_transport_and_reports_counts_only() {
    let selected = Selection::from([("private".into(), "9".into())]);
    let rows = vec![
        json!({"serial":"private","transport":"7","status":"ready"}),
        json!({"serial":"emulator-1"}),
        json!({"serial":"host:5555"}),
        json!({"serial":"conflicted","status":"conflict"}),
    ];
    let v = report(&selected, Some(&rows), Some(100), true);
    assert_eq!(v["status"], "fail");
    assert_eq!(v["counters"]["duplicate_devices_filtered"], 1);
    assert_eq!(v["counters"]["network_devices_filtered"], 1);
    assert_eq!(v["counters"]["emulator_devices_filtered"], 1);
    assert!(!v.to_string().contains("private"));
    assert_eq!(
        report(&selected, None, Some(100), true)["status"],
        "incomplete"
    );
    let current = Selection::from([("private".into(), "7".into())]);
    assert_eq!(
        report(&current, Some(&rows), Some(100), true)["checks"]["devices"],
        "ok"
    );
}
#[test]
fn workspace_probe_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    assert!(workspace(dir.path()).is_some());
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    assert!(workspace(&dir.path().join("missing")).is_none());
}
