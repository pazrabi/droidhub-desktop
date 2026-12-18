//! Package the two sibling binaries built together with cargo build --bins.
use sha2::{Digest, Sha256};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};
const VERSION: &str = env!("CARGO_PKG_VERSION");
fn package(
    source: &Path,
    destination: &Path,
    os: &str,
    signing: Option<(&str, Option<&Path>)>,
    tools: Option<&Path>,
) -> io::Result<PathBuf> {
    let suffix = if os == "windows" { ".exe" } else { "" };
    let mac = os == "macos";
    let name = if mac {
        "DroidHub.app".to_owned()
    } else {
        format!("DroidHub-{VERSION}-{os}-{}", env::consts::ARCH)
    };
    fs::create_dir_all(destination)?;
    let output = destination.join(&name);
    let temp = tempfile::tempdir_in(destination)?;
    let root = temp.path().join(name);
    let bin = if mac {
        root.join("Contents/MacOS")
    } else {
        root.clone()
    };
    let resources = if mac {
        root.join("Contents/Resources")
    } else {
        root.clone()
    };
    fs::create_dir_all(&bin)?;
    fs::create_dir_all(&resources)?;
    let mut files = serde_json::Map::new();
    let mut sha256 = serde_json::Map::new();
    for program in ["droidhub", "droidhub-core"] {
        let file = format!("{program}{suffix}");
        let bytes = fs::copy(source.join(&file), bin.join(&file))?;
        if bytes == 0 {
            return Err(io::Error::other("Пустой исполняемый файл"));
        }
        let mut hash = Sha256::new();
        let mut input = fs::File::open(bin.join(&file))?;
        if io::copy(&mut input, &mut hash)? != bytes {
            return Err(io::Error::other("Размер программы изменился при упаковке"));
        }
        sha256.insert(file.clone(), format!("{:x}", hash.finalize()).into());
        files.insert(file, bytes.into());
    }
    let commit = env!("DROIDHUB_SOURCE_COMMIT");
    let mut passport = serde_json::json!({
        "schema":1,
        "commit":(!commit.is_empty()).then_some(commit),
        "tracked_source_modified":env!("DROIDHUB_SOURCE_CHANGED").parse::<bool>().ok(),
        "rustc":env!("DROIDHUB_RUSTC"),
        "version":VERSION,"os":os,"arch":env::consts::ARCH,"files":files,"sha256":sha256,"profile":if cfg!(debug_assertions){"debug"}else{"release"}});
    if let Some(dir) = tools {
        use droidhub_core::verify_package::{tool_manifest, MAC_TOOLS};
        if !mac {
            return Err(io::Error::other(
                "Комплект инструментов доступен только для сборки macOS",
            ));
        }
        let expected = tool_manifest(dir)?;
        let dest = resources.join("tools");
        fs::create_dir(&dest)?;
        for name in MAC_TOOLS {
            fs::copy(dir.join(name), dest.join(name))?;
        }
        if tool_manifest(&dest)? != expected {
            return Err(io::Error::other(
                "Инструменты изменились во время копирования",
            ));
        }
        passport["tools"] = expected;
    }
    fs::write(
        resources.join("build.json"),
        serde_json::to_vec_pretty(&passport)?,
    )?;
    if mac {
        fs::write(
            resources.join("icon.icns"),
            include_bytes!("../../icon.icns"),
        )?;
        fs::write(
            root.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIconFile</key><string>icon.icns</string>
<key>CFBundleName</key><string>DroidHub</string>
<key>CFBundleExecutable</key><string>droidhub</string>
<key>CFBundleIdentifier</key><string>site.molokohub.droidhub.native</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>{VERSION}</string>
<key>CFBundleVersion</key><string>{VERSION}</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>"#
            ),
        )?;
    }
    if output.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Выберите другую папку. Сборка уже существует.",
        ));
    }
    if let Some((_id, _keychain)) = signing {
        #[cfg(target_os = "macos")]
        droidhub_core::verify_package::sign_package(&root, _id, _keychain, commit)?;
        #[cfg(not(target_os = "macos"))]
        return Err(io::ErrorKind::Unsupported.into());
    }
    fs::rename(root, &output)?;
    Ok(output)
}
fn main() -> io::Result<()> {
    let exe = env::current_exe()?;
    let args: Vec<_> = env::args_os().skip(1).collect();
    let mut rest = Vec::with_capacity(args.len());
    let mut tools_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--tools-dir" && i + 1 < args.len() && tools_dir.is_none() {
            tools_dir = Some(PathBuf::from(&args[i + 1]));
            i += 2;
        } else {
            rest.push(args[i].clone());
            i += 1;
        }
    }
    let tools = tools_dir.as_deref();
    let (directory, signing) = match rest.as_slice() {
        [dir] if !dir.to_string_lossy().starts_with("--") => (dir, None),
        [dir, flag, identity, rest @ ..]
            if flag == "--signing-identity" && cfg!(target_os = "macos") =>
        {
            let keychain = match rest {
                [] => None,
                [key, path] if key == "--signing-keychain" => Some(Path::new(path)),
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            };
            (
                dir,
                Some((
                    identity.to_str().ok_or(io::ErrorKind::InvalidInput)?,
                    keychain,
                )),
            )
        }
        _ => {
            return Err(io::Error::other(
                "Укажите папку сборки. Параметры подписи доступны на Mac.",
            ))
        }
    };
    let path = package(
        exe.parent().unwrap(),
        Path::new(directory),
        env::consts::OS,
        signing,
        tools,
    )?;
    println!("{}", path.display());
    Ok(())
}
#[test]
fn layouts_and_existing_build() {
    for os in ["macos", "windows", "linux"] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let dest = dir.join("dist");
        let suffix = if os == "windows" { ".exe" } else { "" };
        fs::write(dir.join(format!("droidhub{suffix}")), b"app").unwrap();
        assert!(package(dir, &dest, os, None, None).is_err());
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
        fs::write(dir.join(format!("droidhub-core{suffix}")), b"cli").unwrap();
        let root = package(dir, &dest, os, None, None).unwrap();
        let (bin, res) = if os == "macos" {
            assert!(root.join("Contents/Info.plist").is_file());
            (root.join("Contents/MacOS"), root.join("Contents/Resources"))
        } else {
            (root.clone(), root.clone())
        };
        assert_eq!(
            fs::read(bin.join(format!("droidhub{suffix}"))).unwrap(),
            b"app"
        );
        let data: serde_json::Value =
            serde_json::from_slice(&fs::read(res.join("build.json")).unwrap()).unwrap();
        assert_eq!(data["version"], VERSION);
        assert_eq!(data["schema"], 1);
        assert_eq!(data["rustc"], env!("DROIDHUB_RUSTC"));
        if data["commit"].is_null() {
            assert!(data["tracked_source_modified"].is_null());
        } else {
            assert_eq!(data["commit"], env!("DROIDHUB_SOURCE_COMMIT"));
            assert!(data["tracked_source_modified"].is_boolean());
        }
        assert_eq!(
            data["sha256"][format!("droidhub{suffix}")],
            format!("{:x}", Sha256::digest(b"app"))
        );
        assert_eq!(
            package(dir, &dest, os, None, None).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
    }
}

#[test]
fn rejects_partial_bundle_and_untrusted_server_before_publishing() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let dest = dir.join("dist");
    let tools = dir.join("tools");
    fs::create_dir(&tools).unwrap();
    for file in ["droidhub", "droidhub-core"] {
        fs::write(dir.join(file), b"binary").unwrap();
    }
    for file in ["adb", "scrcpy", "ffmpeg", "scrcpy-server"] {
        let path = tools.join(file);
        fs::write(&path, b"wrong version").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let err = package(dir, &dest, "macos", None, Some(&tools)).unwrap_err();
        if file == "scrcpy-server" {
            assert!(err.to_string().contains("5.0.1"));
        }
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    }
    #[cfg(unix)]
    {
        fs::remove_file(tools.join("adb")).unwrap();
        std::os::unix::fs::symlink(dir.join("droidhub"), tools.join("adb")).unwrap();
        assert!(droidhub_core::verify_package::tool_manifest(&tools)
            .unwrap_err()
            .to_string()
            .contains("комплект"));
    }
}
