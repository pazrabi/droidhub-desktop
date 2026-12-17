//! Both desktop entry points expose the same maintenance commands.
use std::{ffi::OsString, io};
pub fn dispatch(args: &[OsString]) -> io::Result<bool> {
    match args {
        #[cfg(target_os = "macos")]
        [op, path, sha, flag, id] if op == "--install-macos" && flag == "--signing-identity" => {
            let info = crate::mac_install::update(
                Some((
                    path.as_ref(),
                    sha.to_str().ok_or(io::ErrorKind::InvalidInput)?,
                )),
                None,
                id.to_str().ok_or(io::ErrorKind::InvalidInput)?,
            )?;
            println!("{info}");
            Ok(())
        }
        #[cfg(target_os = "macos")]
        [op, version, flag, id] if op == "--rollback-macos" && flag == "--signing-identity" => {
            let info = crate::mac_install::update(
                None,
                Some(version.to_str().ok_or(io::ErrorKind::InvalidInput)?),
                id.to_str().ok_or(io::ErrorKind::InvalidInput)?,
            )?;
            println!("{info}");
            Ok(())
        }
        [op] if op == "--schedule-worker" => crate::schedule_service::worker(),
        [op, file] if op == "--background-schedule" => {
            let raw = crate::schedule_service::read_config(std::path::Path::new(file))?;
            crate::schedule_service::start(&raw)?;
            println!("{}", crate::schedule_service::status()?);
            Ok(())
        }
        [op] if op == "--schedule-status" => {
            println!("{}", crate::schedule_service::status()?);
            Ok(())
        }
        [op] if op == "--stop-schedule" => {
            crate::schedule_service::stop()?;
            println!("{}", crate::schedule_service::status()?);
            Ok(())
        }
        [op] if op == "--build-info" => {
            println!("{}", crate::verify_package::installed_passport()?);
            Ok(())
        }
        [op] if op == "--check-vault" || op == "--check-vault-noninteractive" => {
            let count = || {
                crate::vault::list(&crate::paths::storage_dir().join("vault.dhv"))
                    .map_err(|_| "Не удалось проверить хранилище")
                    .and_then(|v| {
                        v["entries"]
                            .as_array()
                            .map(Vec::len)
                            .ok_or("Ошибка формата хранилища")
                    })
            };
            let n = if op == "--check-vault" {
                count()
            } else {
                crate::hub_client::background_read(count)
            }
            .map_err(io::Error::other)?;
            println!("Записей в хранилище: {n}.");
            Ok(())
        }
        [op, flags @ ..] if op == "--autonomy" => autonomy(flags),
        [op] if op == "--provision-hub" => {
            let n = crate::hub_client::provision(&crate::paths::storage_dir(), io::stdin().lock())
                .map_err(io::Error::other)?;
            println!("Hub подключён. Устройств {n}");
            Ok(())
        }
        [op] if op == "--check-hub" || op == "--check-hub-noninteractive" => {
            match crate::hub_client::preflight(
                &crate::paths::storage_dir(),
                op == "--check-hub-noninteractive",
            ) {
                Ok(count) => println!("Hub доступен. Устройств {count}"),
                Err(code) => {
                    eprintln!(
                        "{}",
                        match code {
                            2 => "Автоподключение Hub выключено.",
                            3 => "Не удалось прочитать подключение Hub.",
                            _ => "Hub недоступен или отклонил запрос.",
                        }
                    );
                    std::process::exit(code.into())
                }
            }
            Ok(())
        }
        [op] if op == "--check-telegram" || op == "--provision-telegram" => {
            if op == "--check-telegram" {
                crate::telegram::check()
            } else {
                crate::telegram::provision(io::stdin().lock())
            }
            .map_err(io::Error::other)?;
            println!("Telegram подтвердил бота и чат.");
            Ok(())
        }
        [op, path, flags @ ..] if op == "--schedule" || op == "--check-schedule" => {
            schedule_command(path.as_ref(), op == "--check-schedule", flags, false)
        }
        _ => return Ok(false),
    }?;
    Ok(true)
}

fn autonomy(flags: &[std::ffi::OsString]) -> io::Result<()> {
    let mut path = None;
    let mut validate = false;
    let mut once = false;
    let mut skip = false;
    let mut args = flags.iter();
    while let Some(arg) = args.next() {
        match arg.to_str(){
           Some("--config") if path.is_none()=>path=Some(std::path::PathBuf::from(args.next().ok_or(io::ErrorKind::InvalidInput)?)),
           Some("--once") if !once=>once=true,
           Some("--validate") if !validate=>validate=true,
           Some("--skip-saved-plans") if !skip=>skip=true,
           _=>return Err(io::Error::other("Проверьте параметры --autonomy. Доступны --config, --once, --validate и --skip-saved-plans.")),
        }
    }
    let path = path.unwrap_or_else(|| crate::paths::storage_dir().join("autonomy.json"));
    let opts = [std::ffi::OsString::from("--once")];
    schedule_command(
        &path,
        validate,
        if once && !validate { &opts } else { &[] },
        true,
    )
}

fn schedule_command(
    path: &std::path::Path,
    preview: bool,
    flags: &[std::ffi::OsString],
    legacy: bool,
) -> io::Result<()> {
    use crate::{schedule, scheduler};
    use std::io::{Read, Write};
    if !path.is_file() || !(flags.is_empty() || (!preview && matches!(flags,[v] if v=="--once"))) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut raw = Vec::new();
    std::fs::File::open(path)?
        .take(65537)
        .read_to_end(&mut raw)?;
    let config = if legacy {
        schedule::parse_autonomy(&raw)
    } else {
        schedule::parse(&raw)
    }
    .map_err(io::Error::other)?;
    if preview {
        let mut preview = serde_json::json!({"ok":true,"jobs":config.jobs.len(),"devices":config.health.devices.len(),"timezone":config.zone.to_string(),"poll_seconds":config.health.poll_seconds});
        if config.check_hub {
            preview["check_hub"] = true.into();
        }
        if config.telegram {
            preview["telegram"] = true.into();
        }
        println!("{preview}");
    } else if !flags.is_empty() {
        println!("{}", scheduler::once(&config).map_err(io::Error::other)?);
    } else {
        let service = scheduler::start(config).map_err(io::Error::other)?;
        let mut last = None;
        let mut output = io::stdout().lock();
        loop {
            if let Some(report) = service.latest() {
                if report.get("error").is_some() {
                    return Err(io::Error::other("Ошибка планировщика"));
                }
                if last.as_ref() != Some(&report) {
                    writeln!(output, "{report}")?;
                    output.flush()?;
                    last = Some(report);
                }
            }
            if service.finished() {
                return Err(io::Error::other("Планировщик остановлен"));
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
    }
    Ok(())
}
