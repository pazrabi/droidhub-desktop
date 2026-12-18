use std::path::PathBuf;
pub fn home_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home);
    }
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(profile);
    }
    let drive = std::env::var_os("HOMEDRIVE").unwrap_or_default();
    let path = std::env::var_os("HOMEPATH").unwrap_or_default();
    if !drive.is_empty() || !path.is_empty() {
        let mut combined = drive;
        combined.push(path);
        return PathBuf::from(combined);
    }
    PathBuf::from(".")
}

#[cfg(not(target_os = "macos"))]
fn non_empty_var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .map(PathBuf::from)
}

pub fn storage_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home_dir()
            .join("Library")
            .join("Application Support")
            .join(if cfg!(feature = "mac-lab") {
                "DroidHub Rust Lab"
            } else {
                "DroidHub"
            })
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = non_empty_var("LOCALAPPDATA") {
            return local.join("DroidHub");
        }
        if let Some(app) = non_empty_var("APPDATA") {
            return app.join("DroidHub");
        }
        home_dir().join("AppData").join("Local").join("DroidHub")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(xdg) = non_empty_var("XDG_CONFIG_HOME") {
            return xdg.join("DroidHub");
        }
        home_dir().join(".config").join("DroidHub")
    }
}

/// Source for explicit read-only access to Desktop 1.0.60 files.
pub fn desktop_import_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        home_dir().join("Library/Application Support/DroidHub")
    }
    #[cfg(not(target_os = "macos"))]
    {
        storage_dir()
    }
}

#[cfg(test)]
#[test]
fn desktop_import_is_separate_in_mac_lab() {
    let source = desktop_import_dir();
    assert_eq!(source.file_name().unwrap(), "DroidHub");
    if cfg!(all(target_os = "macos", feature = "mac-lab")) {
        assert_ne!(source, storage_dir());
        assert_eq!(source.parent(), storage_dir().parent());
    } else {
        assert_eq!(source, storage_dir());
    }
}
