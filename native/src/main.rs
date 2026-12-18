#[cfg(windows)]
mod windows_service;
use droidhub_core::{monitor, scan};
use serde_json::Value;
use std::io;
fn main() -> io::Result<()> {
    droidhub_core::verify_package::retain_revision();
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    let demo = args.last().is_some_and(|arg| arg == "--demo");
    if demo {
        args.pop();
    }
    #[cfg(feature = "eframe")]
    if !demo && droidhub_core::maintenance::dispatch(&args)? {
        return Ok(());
    }
    let rows = match args.as_slice() {
        #[cfg(feature = "eframe")]
        [op] if !demo && (op == "--help" || op == "-h") => {
            print!("{}", include_str!("help.txt"));
            return Ok(());
        }
        #[cfg(feature = "eframe")]
        [op, ..]
            if !demo
                && matches!(
                    op.to_str(),
                    Some("--plan" | "--start" | "--check" | "--cancel" | "--active")
                ) =>
        {
            match droidhub_core::commands::execute(&args) {
                Ok(report) => report,
                Err((code, message)) => {
                    eprintln!("{message}");
                    std::process::exit(code)
                }
            }
        }
        #[cfg(feature = "eframe")]
        [op] if op == "--native-worker" && !demo => {
            droidhub_core::runner::entry();
            return Ok(());
        }
        #[cfg(feature = "eframe")]
        [op, path, serial, flags @ ..]
            if !demo && (op == "--input-status" || op == "--input-reconcile") =>
        {
            use droidhub_core::{input, pilot_usb};
            let root = std::path::Path::new(path);
            let serial = serial
                .to_str()
                .filter(|s| pilot_usb::local(s))
                .ok_or(io::ErrorKind::InvalidInput)?;
            if !root.is_dir() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let dir = root.join("device-input");
            let item = input::pending(&dir, serial).map_err(io::Error::other)?;
            match flags {
                [] if op == "--input-status" => {
                    serde_json::json!({"pending":item.map(|(id,action)|serde_json::json!({"id":id,"action":action,"status":"unknown"}))})
                }
                [intent, flag, confirm]
                    if op == "--input-reconcile" && flag == "--confirm" && confirm == serial =>
                {
                    let Some(expected) = item.filter(|(id, _)| intent.to_str() == Some(id)) else {
                        eprintln!("Нет совпадающей незавершённой команды");
                        std::process::exit(2)
                    };
                    if matches!(expected.1.as_str(), "open_settings" | "http_proxy") {
                        return Err(io::Error::other("Используйте сверку в приложении"));
                    }
                    let selected = pilot_usb::targets(&scan(false)?, &[serial.to_owned()])
                        .map_err(io::Error::other)?;
                    input::reconcile_usb(&dir, serial, &selected[serial], &expected)
                        .map_err(io::Error::other)?;
                    serde_json::json!({"reconciled":true,"resent":false})
                }
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            }
        }
        #[cfg(feature = "eframe")]
        [op] if op == "--scenarios" && !demo => {
            serde_json::from_str(include_str!("../scenarios.json"))?
        }
        #[cfg(feature = "eframe")]
        [op, ..]
            if !demo
                && matches!(
                    op.to_str(),
                    Some("--history" | "--events" | "--status" | "--report")
                ) =>
        {
            match droidhub_core::reports::read(&args) {
                Ok(report) => report,
                Err(e) => {
                    let (code, message) = e.exit();
                    eprintln!("{message}");
                    std::process::exit(code)
                }
            }
        }
        #[cfg(feature = "eframe")]
        [op, path] if op == "--check-watchdog" && !demo => {
            let config = read_watchdog(path.as_ref())?;
            serde_json::json!({"ok":true,"device_count":config.devices.len(),"poll_seconds":config.poll_seconds,
                "min_battery":config.min_battery,"max_temperature":config.max_temperature})
        }
        #[cfg(feature = "eframe")]
        [op, path, storage, opts @ ..]
            if op == "--watchdog"
                && !demo
                && (opts.is_empty() || matches!(opts,[flag] if flag=="--once")) =>
        {
            use std::{
                io::Write,
                sync::atomic::AtomicBool,
                time::{SystemTime, UNIX_EPOCH},
            };
            let config = read_watchdog(path.as_ref())?;
            let root = std::path::Path::new(storage);
            if !root.is_dir() {
                return Err(io::Error::other("Укажите папку данных DroidHub"));
            }
            let input = root.join("device-input");
            let mut out = io::stdout().lock();
            loop {
                let mut sample =
                    droidhub_core::watchdog::check(&config, &input, &AtomicBool::new(false));
                sample["timestamp"] = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(io::Error::other)?
                    .as_secs()
                    .into();
                writeln!(out, "{sample}")?;
                out.flush()?;
                if !opts.is_empty() {
                    return Ok(());
                }
                droidhub_core::watchdog::wait_for_poll(
                    config.poll_seconds,
                    &AtomicBool::new(false),
                );
            }
        }
        [op, path, commit] if op == "--verify-release" && !demo => {
            let commit = commit.to_str().ok_or(io::ErrorKind::InvalidInput)?;
            let result = droidhub_core::verify_package::verify_release(path.as_ref(), commit)?;
            println!("{result}");
            return Ok(());
        }
        [op, path, flags @ ..]
            if op == "--verify-package"
                && !demo
                && (flags.is_empty() || matches!(flags,[flag] if flag=="--require-signature")) =>
        {
            let result = droidhub_core::verify_package::verify(path.as_ref(), !flags.is_empty())?;
            println!("{result}");
            return Ok(());
        }
        #[cfg(feature = "eframe")]
        [op, path, seconds, rest @ ..] if op == "--record-pilot" || op == "--record-selected" => {
            use droidhub_core::{pilot_usb, recorder};
            let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
            let duration = seconds
                .to_str()
                .and_then(|v| v.parse().ok())
                .ok_or_else(invalid)?;
            let mut expected = None;
            let (runs, serials) = match rest {
                [count] if op == "--record-selected" => {
                    let runs = count
                        .to_str()
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(invalid)?;
                    let selection = recorder::selection(io::stdin().lock(), demo)?;
                    let serials = selection.keys().cloned().collect();
                    expected = Some(selection);
                    (runs, serials)
                }
                _ if op == "--record-selected" => return Err(invalid()),
                [] if demo => (0, vec![]),
                [count, targets @ ..] if !demo && !targets.is_empty() => {
                    let runs = count
                        .to_str()
                        .and_then(|s| s.parse().ok())
                        .ok_or_else(invalid)?;
                    let serials = targets
                        .iter()
                        .map(|s| s.to_str().map(str::to_owned).ok_or_else(invalid))
                        .collect::<io::Result<Vec<_>>>()?;
                    (runs, serials)
                }
                _ => return Err(invalid()),
            };
            let opts = recorder::Options {
                out: path.as_ref(),
                duration,
                runs,
                serials: &serials,
                demo,
                expected: expected.as_ref(),
            };
            let result = recorder::record(
                opts,
                |s| pilot_usb::presence(&scan(false).ok()?, s),
                pilot_usb::diagnose,
            )?;
            println!("{result}");
            if result["recording_ok"] != true {
                std::process::exit(1)
            }
            return Ok(());
        }
        #[cfg(feature = "eframe")]
        [op, ..]
            if !demo
                && matches!(
                    op.to_str(),
                    Some("--soak-report" | "--audit-pilot" | "--rehearse-pilot")
                ) =>
        {
            match pilot(&args) {
                Ok((report, ok)) => {
                    println!("{report}");
                    if !ok {
                        std::process::exit(1)
                    }
                    return Ok(());
                }
                Err(e) => {
                    eprintln!("Ошибка проверки журнала · {e}");
                    std::process::exit(if op == "--audit-pilot" { 2 } else { 1 })
                }
            }
        }
        [mode, path] if mode == "--record-hotplug" && !demo => {
            return droidhub_core::hotplug::record(
                path.as_ref(),
                io::stdin().lock(),
                io::stderr().lock(),
            )
        }
        [mode, path] if mode == "--hotplug-report" && !demo => {
            droidhub_core::hotplug::report(path.as_ref())?
        }
        #[cfg(feature = "eframe")]
        [mode, src, dst] if !demo && mode == "--compare-journals" => {
            let report = droidhub_core::compare::journals(src.as_ref(), dst.as_ref());
            println!("{report}");
            if report["ok"] != true {
                std::process::exit(1)
            }
            return Ok(());
        }
        #[cfg(feature = "eframe")]
        [mode, src, dst] if !demo && mode == "--backup-storage" => {
            droidhub_core::storage::snapshot(src.as_ref(), dst.as_ref(), None)?
        }
        #[cfg(feature = "eframe")]
        [mode, src, dst, organizer] if !demo && mode == "--backup-storage" => {
            droidhub_core::storage::snapshot(src.as_ref(), dst.as_ref(), Some(organizer.as_ref()))?
        }
        #[cfg(feature = "eframe")]
        [mode, src, dst] if !demo && mode == "--restore-storage" => {
            droidhub_core::storage::restore(src.as_ref(), dst.as_ref())?
        }
        [] => Value::Array(scan(demo)?),
        #[cfg(feature = "eframe")]
        [mode, source, out] if mode == "--backup-journal" && !demo => {
            droidhub_core::backup::snapshot(source.as_ref(), out.as_ref())?
        }
        #[cfg(windows)]
        [mode, path] if mode == "--windows-service" && !demo => {
            return windows_service::dispatch(path.into())
        }
        [mode, path] if mode == "--stop-monitor" => return monitor::stop(path.as_ref(), demo),
        [mode, path] if mode == "--monitor-status" => {
            let running = monitor::running(path.as_ref())?;
            serde_json::json!({"running":running,"available":running && monitor::read(path.as_ref(),demo).is_ok()})
        }
        [mode, path] if mode == "--monitor" => return monitor::run(path.as_ref(), demo),
        [mode, path] if mode == "--snapshot" => monitor::read(path.as_ref(), demo)?,
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    println!("{rows}");
    Ok(())
}

#[cfg(feature = "eframe")]
fn read_watchdog(path: &std::path::Path) -> io::Result<droidhub_core::watchdog::Config> {
    use std::io::Read;
    if !path.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut raw = Vec::new();
    std::fs::File::open(path)?
        .take(65537)
        .read_to_end(&mut raw)?;
    droidhub_core::watchdog::parse(&raw).map_err(io::Error::other)
}

#[cfg(feature = "eframe")]
fn pilot(args: &[std::ffi::OsString]) -> io::Result<(Value, bool)> {
    use droidhub_core::pilot;
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    match args {
        [op, path, opts @ ..] if op == "--soak-report" => {
            let mut warmup = None;
            let mut strict = false;
            let mut it = opts.iter();
            while let Some(opt) = it.next() {
                match opt.to_str() {
                    Some("--strict") if !strict => strict = true,
                    Some("--warmup-sec") if warmup.is_none() => {
                        warmup = Some(
                            it.next()
                                .and_then(|v| v.to_str()?.parse::<f64>().ok())
                                .ok_or_else(invalid)?,
                        )
                    }
                    _ => return Err(invalid()),
                }
            }
            let v = pilot::report(path.as_ref(), warmup.unwrap_or(600.))?;
            let ok = !strict || (v["synthetic"] == false && v["status"] == "pass");
            Ok((v, ok))
        }
        [op, path, db] if op == "--audit-pilot" => {
            let v = pilot::audit(path.as_ref(), db.as_ref())?;
            let ok = v["match"] == true;
            Ok((v, ok))
        }
        [op, path, n] if op == "--rehearse-pilot" => {
            let v = pilot::rehearse(
                path.as_ref(),
                n.to_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(invalid)?,
            )?;
            let ok = v["status"] == "pass";
            Ok((v, ok))
        }
        _ => Err(invalid()),
    }
}
