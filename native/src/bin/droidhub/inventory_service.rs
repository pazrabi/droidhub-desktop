//! Read-only Windows Service Control Manager client.
use super::*;
use std::ptr::null;
use windows_sys::{
    core::w,
    Win32::{Foundation::ERROR_SERVICE_DOES_NOT_EXIST, System::Services::*},
};

struct Handle(SC_HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // Each handle is owned, non-null, and closed exactly once.
        unsafe {
            CloseServiceHandle(self.0);
        }
    }
}

fn query() -> io::Result<&'static str> {
    // Local default SCM database. No configuration or control rights.
    let scm = unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        return Err(io::Error::last_os_error());
    }
    let scm = Handle(scm);
    let svc = unsafe { OpenServiceW(scm.0, w!("DroidHubInventory"), SERVICE_QUERY_STATUS) };
    if svc.is_null() {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) {
            Ok("Не зарегистрирована")
        } else {
            Err(e)
        };
    }
    let svc = Handle(svc);
    let mut info = SERVICE_STATUS::default();
    if unsafe { QueryServiceStatus(svc.0, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(match info.dwCurrentState {
        SERVICE_RUNNING => "Работает",
        SERVICE_STOPPED if info.dwWin32ExitCode != 0 => "Остановлена с ошибкой",
        SERVICE_STOPPED => "Остановлена",
        SERVICE_START_PENDING => "Запускается",
        SERVICE_STOP_PENDING => "Останавливается",
        SERVICE_PAUSED => "Приостановлена",
        _ => "Переходное состояние",
    })
}

struct Report {
    service: &'static str,
    snapshot: io::Result<Option<usize>>,
}
#[derive(Default)]
pub(super) struct Panel {
    file: Option<String>,
    task: Option<thread::JoinHandle<Report>>,
    report: Option<Report>,
    failed: bool,
}
impl Panel {
    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        ui.collapsing("Служба Windows · DroidHubInventory", |ui| {
            ui.weak("Для работы до входа пользователя требуется отдельно зарегистрированная служба и запущенный ADB. Управление службой доступно в диспетчере служб Windows.");
            let text=self.file.get_or_insert_with(|| std::env::var_os("ProgramData")
                .map(PathBuf::from).unwrap_or_else(||PathBuf::from(r"C:\ProgramData"))
                .join(r"DroidHub\Inventory\park.json").display().to_string());
            ui.label("Путь к снимку службы");
            if ui.add_enabled(self.task.is_none(),egui::TextEdit::singleline(text).desired_width(f32::INFINITY)).changed() {
                self.report=None;
                self.failed=false;
            }
            let path=PathBuf::from(text.trim());
            if !path.is_absolute() || !matches!(path.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::Disk(_))) || !path.extension().is_some_and(|ext|ext.eq_ignore_ascii_case("json")) {
                ui.label("Укажите полный путь к JSON на локальном диске.");
                return;
            }
            if self.task.as_ref().is_some_and(|t|t.is_finished()) {
                self.report=self.task.take().unwrap().join().ok();
                self.failed=self.report.is_none();
            }
            if self.task.is_some() {
                ui.spinner();
                ui.ctx().request_repaint_after(Duration::from_millis(100));
                return;
            }
            if ui.button("Проверить службу и файл").clicked(){
                self.report=None;
                self.failed=false;
                self.task=Some(thread::spawn(move ||Report{service:query().unwrap_or("Нет доступа к состоянию службы"),snapshot:status(&path)}));
                ui.ctx().request_repaint();
                return;
            }
            if let Some(report)=&self.report {
                ui.label(format!("Служба · {}",report.service));
                match report.snapshot {
                    Ok(Some(count)) => {
                        ui.label(format!("На момент проверки в снимке устройств · {count}"));
                        if ui.button("Открыть парк только для просмотра").clicked(){
                            self.failed=open_viewer(&path).is_err();
                        }
                    }
                    Ok(None)=>{ui.label("По указанному пути нет активного монитора.");}
                    Err(_)=>{ui.label("Снимок недоступен. Проверьте путь, права чтения и состояние ADB.");}
                }
            }
            if self.failed { ui.colored_label(crate::chrome::colors().error,"Не удалось завершить операцию."); }
        });
    }
}
fn open_viewer(path: &Path) -> io::Result<()> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--snapshot")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
