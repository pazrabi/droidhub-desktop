//! Optional visible window at user login. Never enable during installation.
use eframe::egui;
#[cfg(any(test, windows, target_os = "macos"))]
use std::io;

#[cfg(any(test, windows, target_os = "macos"))]
fn change(
    current: Option<&[u8]>,
    expected: &[u8],
    enable: Option<bool>,
) -> io::Result<Option<bool>> {
    if current.is_some_and(|v| v != expected) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists,"Запись принадлежит другой сборке или изменена. Проверьте объекты входа в настройках ОС."));
    }
    Ok(enable.filter(|v| *v != current.is_some()))
}

#[cfg(any(test, target_os = "macos"))]
fn mac_data(exe: &str) -> io::Result<String> {
    if !exe.starts_with('/') || exe.chars().any(char::is_control) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = exe
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>site.molokohub.droidhub.native.login</string>
<key>ProgramArguments</key><array><string>{path}</string><string>--login</string></array>
<key>RunAtLoad</key><true/>
<key>LimitLoadToSessionType</key><string>Aqua</string>
</dict></plist>
"#
    ))
}

#[cfg(any(test, target_os = "macos"))]
fn mac_update(path: &std::path::Path, exe: &str, enable: Option<bool>) -> io::Result<bool> {
    use std::{fs, io::Write};
    let expected = mac_data(exe)?;
    let current = match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && m.len() < 16384 => Some(fs::read(path)?),
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    match change(current.as_deref(), expected.as_bytes(), enable)? {
        Some(true) => {
            let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
            fs::create_dir_all(dir)?;
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            temp.write_all(expected.as_bytes())?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(path).map_err(|e| e.error)?;
        }
        Some(false) => fs::remove_file(path)?,
        None => {}
    }
    Ok(enable.unwrap_or(current.is_some()))
}

#[cfg(target_os = "macos")]
fn update(enable: Option<bool>) -> io::Result<bool> {
    let home = std::env::home_dir().ok_or(io::ErrorKind::NotFound)?;
    let path = home.join("Library/LaunchAgents/site.molokohub.droidhub.native.login.plist");
    let exe = std::env::current_exe()?;
    mac_update(
        &path,
        exe.to_str().ok_or(io::ErrorKind::InvalidInput)?,
        enable,
    )
}

#[cfg(any(test, windows))]
fn windows_data(exe: &str) -> io::Result<Vec<u8>> {
    let cmd = format!("\"{exe}\" --login");
    if exe.is_empty()
        || exe.contains('"')
        || exe.chars().any(char::is_control)
        || cmd.encode_utf16().count() >= 260
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(cmd
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect())
}

#[cfg(windows)]
fn update(enable: Option<bool>) -> io::Result<bool> {
    use std::ptr::{null, null_mut};
    use windows_sys::{
        core::w,
        Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::Registry::*},
    };
    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
    let exe = std::env::current_exe()?;
    let expected = windows_data(exe.to_str().ok_or(io::ErrorKind::InvalidInput)?)?;
    let path = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let name = w!("DroidHub Desktop Native");
    let mut raw = null_mut();
    let access = KEY_QUERY_VALUE | if enable.is_some() { KEY_SET_VALUE } else { 0 };
    // Only the current user's Run key. All strings are NUL-terminated UTF-16.
    let code = unsafe {
        if enable == Some(true) {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path,
                0,
                null(),
                0,
                access,
                null(),
                &mut raw,
                null_mut(),
            )
        } else {
            RegOpenKeyExW(HKEY_CURRENT_USER, path, 0, access, &mut raw)
        }
    };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let key = Key(raw);
    let mut buf = [0u8; 1024];
    let mut len = buf.len() as u32;
    let mut kind = 0;
    let result =
        unsafe { RegQueryValueExW(key.0, name, null(), &mut kind, buf.as_mut_ptr(), &mut len) };
    let current = match result {
        ERROR_FILE_NOT_FOUND => None,
        0 if kind == REG_SZ => Some(&buf[..len as usize]),
        0 => return Err(io::ErrorKind::AlreadyExists.into()),
        e => return Err(io::Error::from_raw_os_error(e as i32)),
    };
    let code = match change(current, &expected, enable)? {
        Some(true) => unsafe {
            RegSetValueExW(
                key.0,
                name,
                0,
                REG_SZ,
                expected.as_ptr(),
                expected.len() as u32,
            )
        },
        Some(false) => unsafe { RegDeleteValueW(key.0, name) },
        None => 0,
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(enable.unwrap_or(current.is_some()))
}

#[derive(Default)]
pub struct Login {
    #[cfg(any(windows, target_os = "macos"))]
    state: Option<Result<bool, String>>,
}
impl Login {
    pub fn show(&mut self, ui: &mut egui::Ui) {
        #[cfg(not(any(windows, target_os = "macos")))]
        ui.weak("Запуск окна при входе доступен на macOS и Windows.");
        #[cfg(any(windows, target_os = "macos"))]
        ui.collapsing("Запуск при входе в систему", |ui| {
            self.controls(ui)
        });
    }
    #[cfg(any(windows, target_os = "macos"))]
    fn controls(&mut self, ui: &mut egui::Ui) {
        ui.weak("Открывать окно DroidHub для текущего пользователя. Сначала переместите сборку в постоянную папку.");
        if self.state.is_none() || ui.small_button("Проверить настройку").clicked()
        {
            self.state = Some(update(None).map_err(|e| e.to_string()));
        }
        match self.state.as_ref().unwrap() {
            Ok(on) => {
                let mut enabled = *on;
                if ui
                    .checkbox(&mut enabled, "Открывать DroidHub при входе")
                    .changed()
                {
                    self.state = Some(
                        update(Some(enabled))
                            .and_then(|_| update(None))
                            .map_err(|e| e.to_string()),
                    );
                }
            }
            Err(e) => {
                ui.colored_label(crate::chrome::colors().error, e);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mac_login_roundtrip_and_foreign_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("LaunchAgents/login.plist");
        let exe = "/Apps/A & <B>/DroidHub.app/Contents/MacOS/droidhub";
        assert!(!mac_update(&file, exe, None).unwrap());
        assert!(!file.exists());
        for _ in 0..2 {
            assert!(mac_update(&file, exe, Some(true)).unwrap());
        }
        let xml = std::fs::read_to_string(&file).unwrap();
        assert!(xml.contains("A &amp; &lt;B&gt;") && xml.contains("--login"));
        assert!(mac_update(&file, "/other", Some(false)).is_err());
        assert!(!mac_update(&file, exe, Some(false)).unwrap());
        std::fs::write(&file, b"foreign").unwrap();
        for v in [None, Some(false), Some(true)] {
            assert!(mac_update(&file, exe, v).is_err());
        }
        assert_eq!(std::fs::read(file).unwrap(), b"foreign");
        assert!(mac_data("relative").is_err());
    }
    #[test]
    fn windows_login_unicode_quoted_and_scoped() {
        let bytes = windows_data(r"C:\Мои программы\droidhub.exe").unwrap();
        let wide: Vec<_> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect();
        assert_eq!(
            String::from_utf16(&wide).unwrap(),
            "\"C:\\Мои программы\\droidhub.exe\" --login\0"
        );
        assert_eq!(change(Some(&bytes), &bytes, Some(true)).unwrap(), None);
        assert!(change(Some(b"foreign"), &bytes, Some(false)).is_err());
        assert!(windows_data("bad\"path").is_err());
        assert!(windows_data(&"a".repeat(260)).is_err());
    }
}
