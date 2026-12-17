//! Foreground SCM entry point for the read-only, local USB inventory.
use std::{
    ffi::c_void,
    io,
    path::PathBuf,
    ptr::null,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    thread,
    time::Duration,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR},
        System::Services::*,
    },
};

static PATH: OnceLock<PathBuf> = OnceLock::new();
static STOP: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn control(
    code: u32,
    _event: u32,
    _data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => STOP.store(true, Ordering::Release),
        SERVICE_CONTROL_INTERROGATE => {}
        _ => return ERROR_CALL_NOT_IMPLEMENTED,
    }
    0
}

fn report(
    handle: SERVICE_STATUS_HANDLE,
    state: u32,
    checkpoint: u32,
    failed: bool,
) -> io::Result<()> {
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: if failed {
            ERROR_SERVICE_SPECIFIC_ERROR
        } else {
            0
        },
        dwServiceSpecificExitCode: u32::from(failed),
        dwCheckPoint: checkpoint,
        dwWaitHint: if checkpoint > 0 { 15000 } else { 0 },
    };
    // Only the service main thread reports status. The handler only sets STOP.
    if unsafe { SetServiceStatus(handle, &status) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn serve(handle: SERVICE_STATUS_HANDLE) -> io::Result<()> {
    report(handle, SERVICE_START_PENDING, 1, false)?;
    let path = PATH.get().ok_or(io::ErrorKind::InvalidInput)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = thread::Builder::new().spawn(move || {
        droidhub_core::monitor::run_until(
            path,
            false,
            || tx.send(()).map_err(io::Error::other),
            || STOP.load(Ordering::Acquire),
        )
    })?;
    let started = rx.recv_timeout(Duration::from_secs(10)).is_ok();
    let result = if started {
        report(handle, SERVICE_RUNNING, 0, false)
    } else {
        Err(io::ErrorKind::TimedOut.into())
    };
    if result.is_err() {
        STOP.store(true, Ordering::Release)
    }
    let mut tick = 0;
    while !worker.is_finished() {
        if STOP.load(Ordering::Acquire) {
            if tick % 10 == 0 {
                let _ = report(handle, SERVICE_STOP_PENDING, 1 + tick / 10, false);
            }
            tick += 1;
        }
        thread::sleep(Duration::from_millis(100));
    }
    worker
        .join()
        .map_err(|_| io::Error::other("monitor failed"))??;
    result
}

unsafe extern "system" fn main_service(_count: u32, _args: *mut *mut u16) {
    let handle =
        unsafe { RegisterServiceCtrlHandlerExW(w!("DroidHubInventory"), Some(control), null()) };
    if handle.is_null() {
        return;
    }
    let failed = !matches!(std::panic::catch_unwind(|| serve(handle)), Ok(Ok(())));
    let _ = report(handle, SERVICE_STOPPED, 0, failed);
}

pub fn dispatch(path: PathBuf) -> io::Result<()> {
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
        || !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("json"))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    PATH.set(path).map_err(|_| io::ErrorKind::AlreadyExists)?;
    let mut name: Vec<u16> = "DroidHubInventory".encode_utf16().chain([0]).collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(main_service),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // The dispatcher blocks until the service exits. Both buffers outlive it.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
