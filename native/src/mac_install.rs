//! Native signed app updates. Keep the legacy Python app and its backups separate.
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const NAME: &str = "DroidHub Native.app";
const STORE: &str = ".DroidHub-native-updates.noindex";
fn err(text: &'static str) -> io::Error {
    io::Error::other(text)
}
fn valid_version(v: &str) -> bool {
    v.len() <= 32
        && v.split('.').count() == 3
        && v.split('.')
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}
fn hex(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn directory(p: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => Ok(true),
        Ok(_) => Err(err("Ожидается обычный каталог без символических ссылок.")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
fn lock(parent: &Path) -> io::Result<(PathBuf, fs::File)> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if !directory(parent)? {
        fs::DirBuilder::new().mode(0o755).create(parent)?;
    }
    let store = parent.join(STORE);
    if !directory(&store)? {
        fs::DirBuilder::new().mode(0o700).create(&store)?;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .truncate(false)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(store.join("install.lock"))?;
    if !file.metadata()?.is_file() {
        return Err(err("Повреждён файл блокировки."));
    }
    file.try_lock()
        .map_err(|_| err("Установка уже выполняется."))?;
    Ok((store, file))
}

fn find_backup(
    store: &Path,
    version: &str,
    verify: impl Fn(&Path) -> io::Result<Value>,
) -> io::Result<(PathBuf, Value)> {
    let mut matched: Option<(PathBuf, Value)> = None;
    for entry in fs::read_dir(store)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with("rollback-")
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let path = entry.path().join(NAME);
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let Ok(info) = verify(&path) else { continue };
        if info["version"] != version {
            continue;
        }
        if let Some((_, prior)) = &matched {
            if prior != &info {
                return Err(err(
                    "Для этой версии найдено несколько разных подписанных сборок.",
                ));
            }
        } else {
            matched = Some((path, info));
        }
    }
    matched.ok_or_else(|| err("Подписанная резервная копия этой версии не найдена."))
}

// The stage must already be persistent before exchange. Never clean it on error:
// it may contain the user's only good app if restoration itself fails.
fn activate(
    target: &Path,
    stage: &Path,
    installed: bool,
    swap: impl Fn(&Path, &Path, bool) -> io::Result<()>,
    check: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    swap(stage, target, installed)?;
    if let Err(failure) = check(target) {
        swap(target,stage,installed).map_err(|_|err("Не удалось вернуть предыдущую сборку. Сохраните оба каталога в Applications и .DroidHub-native-updates.noindex."))?;
        return Err(failure);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn replace(from: &Path, to: &Path, installed: bool) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    let flags = if installed {
        libc::RENAME_SWAP
    } else {
        libc::RENAME_EXCL
    };
    // Both NUL-terminated strings outlive the syscall. No fallback to a delete.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn in_use(processes: &[u8], target: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let bin = target.join("Contents/MacOS");
    let prefix = bin.as_os_str().as_bytes();
    processes.split(|b| *b == b'\n').any(|line| {
        let line = line.trim_ascii_start();
        let matches = |path: &[u8]| {
            path.strip_prefix(prefix)
                .is_some_and(|s| s.starts_with(b"/"))
        };
        matches(line) || line.strip_prefix(b"/private").is_some_and(matches)
    })
}

#[cfg(target_os = "macos")]
fn closed(target: &Path) -> io::Result<()> {
    use std::process::Command;
    let output = Command::new("/bin/ps")
        .args(["-axww", "-o", "comm="])
        .output()?;
    if !output.status.success()
        || output.stdout.is_empty()
        || in_use(&output.stdout, target)
        || in_use(&output.stdout, &target.canonicalize()?)
    {
        return Err(err(
            "Закройте DroidHub Native и его фоновые процессы перед заменой.",
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn update(
    source: Option<(&Path, &str)>,
    rollback: Option<&str>,
    id: &str,
) -> io::Result<Value> {
    use crate::verify_package::signed_release;
    use serde_json::json;
    use std::process::{Command, Stdio};
    if !cfg!(target_arch = "aarch64") || !hex(id) {
        return Err(err("Требуются Mac arm64 и отпечаток сертификата."));
    }
    let verify = |path: &Path| signed_release(path, id, None);
    let incoming = match (source, rollback) {
        (Some((path, sha)), None) if hex(sha) && path.is_absolute() => {
            let info = signed_release(path, id, Some(sha))?;
            if info["version"] != env!("CARGO_PKG_VERSION") {
                return Err(err("Используйте установщик той же версии, что и пакет."));
            }
            Some((path, info))
        }
        (None, Some(v)) if valid_version(v) => None,
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let parent = std::env::home_dir()
        .filter(|p| p.is_absolute())
        .ok_or(io::ErrorKind::NotFound)?
        .join("Applications");
    let target = parent.join(NAME);
    let (store, _guard) = lock(&parent)?;
    let installed = directory(&target)?;
    let previous = if installed {
        Some(verify(&target)?)
    } else {
        None
    };
    let (stage, expected, temp) = if let Some((path, info)) = incoming {
        if previous.as_ref() == Some(&info) {
            return Ok(json!({"changed":false,"version":info["version"]}));
        }
        let dir = tempfile::Builder::new()
            .prefix("rollback-")
            .tempdir_in(&store)?;
        let stage = dir.path().join(NAME);
        if !Command::new("/usr/bin/ditto")
            .arg(path)
            .arg(&stage)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success()
        {
            return Err(err("Не удалось подготовить копию приложения."));
        }
        (stage, info, Some(dir))
    } else {
        let version = rollback.ok_or(io::ErrorKind::InvalidInput)?;
        let prior = previous
            .as_ref()
            .ok_or_else(|| err("Сначала установите DroidHub Native."))?;
        if prior["version"] == version {
            return Ok(json!({"changed":false,"version":version}));
        }
        let (stage, info) = find_backup(&store, version, verify)?;
        (stage, info, None)
    };
    if verify(&stage)? != expected {
        return Err(err("Копия отличается от проверенного пакета."));
    }
    if let Some(prior) = &previous {
        if &verify(&target)? != prior {
            return Err(err("Приложение изменилось во время подготовки."));
        }
        closed(&target)?;
    }
    let kept = temp.map(|dir| dir.keep());
    activate(&target, &stage, installed, replace, |p| {
        if verify(p)? != expected {
            return Err(err("Проверка установленного приложения не пройдена."));
        }
        if let Some(prior) = &previous {
            if &verify(&stage)? != prior {
                return Err(err("Проверка резервной копии не пройдена."));
            }
        }
        Ok(())
    })?;
    if !installed {
        if let Some(empty) = kept {
            let _ = fs::remove_dir(empty);
        }
    }
    Ok(
        json!({"changed":true,"version":expected["version"],"commit":expected["commit"],"backup":installed,"rollback":rollback.is_some()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::symlink;

    #[test]
    fn exact_version_and_certificate() {
        for v in ["1.1.1", "0.0.0", "10.25.123"] {
            assert!(valid_version(v));
        }
        for v in [
            "1", "1.2", "1.2.", "1.2.3a", "../1.2.3", "1.2.3.4", " 1.2.3",
        ] {
            assert!(!valid_version(v));
        }
        assert!(hex(&"a0CB".repeat(10)));
        for s in ["short", "", &"Z".repeat(40), &"f".repeat(41)] {
            assert!(!hex(s));
        }
    }

    #[test]
    fn running_helpers_block_their_own_app_only() {
        let target = Path::new("/Users/Mike/Applications/DroidHub Native.app");
        for exe in ["droidhub", "droidhub-core"] {
            let line = format!("/other\n  {}/Contents/MacOS/{exe}\n", target.display());
            assert!(in_use(line.as_bytes(), target));
        }
        assert!(!in_use(
            b"/Users/Mike/Applications/DroidHub Native.app/Contents/MacOS-old/droidhub",
            target
        ));
        assert!(!in_use(
            b"/Users/Mike/Applications/DroidHub.app/Contents/MacOS/droidhub",
            target
        ));
        assert!(in_use(
            b"/private/tmp/Test.app/Contents/MacOS/test",
            Path::new("/tmp/Test.app")
        ));
    }

    #[test]
    fn single_installer_and_no_symlink_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().join("Applications");
        let (root, guard) = lock(&parent).unwrap();
        assert!(lock(&parent).is_err());
        drop(guard);
        assert!(lock(&parent).is_ok());
        let file = root.join("install.lock");
        fs::remove_file(&file).unwrap();
        symlink(tmp.path().join("external"), file).unwrap();
        assert!(lock(&parent).is_err());
        assert!(!tmp.path().join("external").exists());
        symlink(&parent, tmp.path().join("link")).unwrap();
        assert!(lock(&tmp.path().join("link")).is_err());
        symlink(&root, parent.join(NAME)).unwrap();
        assert!(directory(&parent.join(NAME)).is_err());
    }

    #[test]
    fn backups_ignore_links_and_reject_ambiguous_revision() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path();
        let make = |folder: &str, hash: &str| {
            let path = store.join(folder).join(NAME);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("id"), hash).unwrap();
            path
        };
        let verify = |path: &Path| {
            Ok(json!({"version":"1.0.2","commit":fs::read_to_string(path.join("id"))?}))
        };
        let other = make("unrelated", "ignored");
        symlink(other.parent().unwrap(), store.join("rollback-link")).unwrap();
        fs::create_dir(store.join("rollback-nested")).unwrap();
        symlink(&other, store.join("rollback-nested").join(NAME)).unwrap();
        assert!(find_backup(store, "1.0.2", verify).is_err());
        let first = make("rollback-1", "first");
        assert_eq!(find_backup(store, "1.0.2", verify).unwrap().0, first);
        make("rollback-2", "first");
        assert!(find_backup(store, "1.0.2", verify).is_ok());
        assert!(find_backup(store, "1.0.3", verify).is_err());
        make("rollback-3", "second");
        assert!(find_backup(store, "1.0.2", verify).is_err());
    }

    #[cfg(target_os = "linux")]
    fn replace(from: &Path, to: &Path, installed: bool) -> io::Result<()> {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let a = CString::new(from.as_os_str().as_bytes())?;
        let b = CString::new(to.as_os_str().as_bytes())?;
        let flags = if installed {
            libc::RENAME_EXCHANGE
        } else {
            libc::RENAME_NOREPLACE
        };
        // Exercise the same swap/exclusive semantics in temp directories on Linux.
        if unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                a.as_ptr(),
                libc::AT_FDCWD,
                b.as_ptr(),
                flags,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn atomic_install_update_rollback_and_failed_validation() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join(NAME);
        let stage = tmp.path().join("rollback-test").join(NAME);
        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join("version"), "old").unwrap();
        let version = |dir: &Path| fs::read_to_string(dir.join("version")).unwrap();
        let fail = |_: &Path| Err(err("validation"));
        assert!(activate(&target, &stage, false, replace, fail).is_err());
        assert!(!target.exists());
        assert_eq!(version(&stage), "old");
        activate(&target, &stage, false, replace, |_| Ok(())).unwrap();
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("version"), "new").unwrap();
        assert!(activate(&target, &stage, false, replace, |_| Ok(())).is_err());
        assert!(activate(&target, &stage, true, replace, fail).is_err());
        assert_eq!(version(&target), "old");
        assert_eq!(version(&stage), "new");
        activate(&target, &stage, true, replace, |_| Ok(())).unwrap();
        assert_eq!(version(&target), "new");
        assert_eq!(version(&stage), "old");
        activate(&target, &stage, true, replace, |_| Ok(())).unwrap();
        assert_eq!(version(&target), "old");
        assert_eq!(version(&stage), "new");
    }

    #[test]
    fn restoration_error_preserves_backup_location_in_message() {
        let count = std::cell::Cell::new(0);
        let swap = |_: &Path, _: &Path, _: bool| {
            count.set(count.get() + 1);
            if count.get() == 1 {
                Ok(())
            } else {
                Err(err("restore"))
            }
        };
        let e = activate(Path::new("one"), Path::new("two"), true, swap, |_| {
            Err(err("verify"))
        })
        .unwrap_err();
        assert_eq!(count.get(), 2);
        assert!(e.to_string().contains(STORE));
    }
}
