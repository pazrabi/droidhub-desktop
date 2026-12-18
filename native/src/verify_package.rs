//! Недеструктивная проверка собранного пакета DroidHub.
//!
//! Пакет не изменяется: проверяются структура каталога, паспорт `build.json`,
//! размеры и контрольные суммы файлов, а в macOS — `Info.plist`, архитектура
//! обоих бинарей и подпись. Для подписанного .app главный файл защищён
//! подписью всего пакета, ядро также проверяется по SHA-256. Проверяемые программы
//! никогда не запускаются: вызываются только системные утилиты macOS по
//! фиксированным абсолютным путям. Символические ссылки в пакете запрещены.
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Read},
    path::Path,
};

pub(crate) const SCRCPY_SERVER_SHA256: &str =
    "764eb6f79811d5211fe9df341120882ba9994c7a61b897d7bf3fb662e53bc536";
pub const MAC_TOOLS: [&str; 4] = ["adb", "scrcpy", "ffmpeg", "scrcpy-server"];

/// Collect only a flat, complete tool set. Never follow links or run the files.
pub fn tool_manifest(dir: &Path) -> io::Result<Value> {
    let bad = || invalid("Неверный комплект инструментов DroidHub");
    if !dir.symlink_metadata()?.is_dir() || fs::read_dir(dir)?.count() != MAC_TOOLS.len() {
        return Err(bad());
    }
    let mut tools = Map::new();
    for name in MAC_TOOLS {
        let path = dir.join(name);
        let meta = path.symlink_metadata().map_err(unreadable)?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(bad());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if name != "scrcpy-server" && meta.permissions().mode() & 0o111 == 0 {
                return Err(bad());
            }
        }
        let digest = sha256(&path, None, VERSION)?;
        if name == "scrcpy-server" && digest != SCRCPY_SERVER_SHA256 {
            return Err(invalid("Не подтверждён scrcpy-server 5.0.1"));
        }
        tools.insert(
            name.into(),
            serde_json::json!({"size":meta.len(),"sha256":digest}),
        );
    }
    Ok(Value::Object(tools))
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
const PROGRAMS: [&str; 2] = ["droidhub", "droidhub-core"];
const MAX_PASSPORT: u64 = 64 * 1024;
#[cfg(target_os = "macos")]
const MAX_PLIST: u64 = 256 * 1024;
#[cfg(any(target_os = "macos", test))]
const BUNDLE_ID: &str = "site.molokohub.droidhub.native";
#[cfg(any(target_os = "macos", test))]
const EXECUTABLE: &str = "droidhub";
#[cfg(target_os = "macos")]
const LIPO: &str = "/usr/bin/lipo";
#[cfg(target_os = "macos")]
const CODESIGN: &str = "/usr/bin/codesign";

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

fn unreadable(error: io::Error) -> io::Error {
    match error.kind() {
        io::ErrorKind::NotFound => io::Error::new(io::ErrorKind::NotFound, "Файл пакета не найден"),
        io::ErrorKind::PermissionDenied => io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Нет доступа к файлу пакета",
        ),
        _ => io::Error::other("Не удалось прочитать файл пакета"),
    }
}

fn program_names() -> Vec<String> {
    PROGRAMS
        .iter()
        .map(|program| {
            if env::consts::OS == "windows" {
                format!("{program}.exe")
            } else {
                (*program).to_owned()
            }
        })
        .collect()
}

fn binary_directory(root: &Path) -> std::path::PathBuf {
    if cfg!(target_os = "macos") {
        root.join("Contents/MacOS")
    } else {
        root.to_path_buf()
    }
}

fn resources_directory(root: &Path) -> std::path::PathBuf {
    if cfg!(target_os = "macos") {
        root.join("Contents/Resources")
    } else {
        root.to_path_buf()
    }
}

fn walk(path: &Path, depth: usize, remaining: &mut usize) -> io::Result<()> {
    if depth > 16 || *remaining == 0 {
        return Err(invalid("Слишком много вложенных элементов в пакете"));
    }
    *remaining -= 1;
    let metadata = fs::symlink_metadata(path).map_err(unreadable)?;
    let kind = metadata.file_type();
    if kind.is_symlink() {
        return Err(invalid("Пакет не должен содержать символических ссылок"));
    }
    if kind.is_dir() {
        for entry in fs::read_dir(path).map_err(unreadable)? {
            walk(&entry.map_err(unreadable)?.path(), depth + 1, remaining)?;
        }
    } else if !kind.is_file() {
        return Err(invalid("Пакет содержит элемент неподдерживаемого типа"));
    }
    Ok(())
}

pub fn installed_passport() -> io::Result<Value> {
    let exe = env::current_exe().map_err(unreadable)?;
    let dir = exe
        .parent()
        .ok_or_else(|| invalid("Не удалось определить каталог сборки"))?;
    let root = if cfg!(target_os = "macos") {
        dir.parent()
            .and_then(Path::parent)
            .filter(|p| p.extension().is_some_and(|s| s == "app"))
            .ok_or_else(|| invalid("Ожидается пакет приложения macOS"))?
    } else {
        dir
    };
    let passport = read_passport(&resources_directory(root).join("build.json"))?;
    if text_field(&passport, "version")? != VERSION
        || text_field(&passport, "os")? != env::consts::OS
    {
        return Err(invalid("Паспорт от другой сборки"));
    }
    Ok(Value::Object(passport))
}

fn read_passport(path: &Path) -> io::Result<Map<String, Value>> {
    let metadata = fs::symlink_metadata(path).map_err(unreadable)?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_PASSPORT {
        return Err(invalid("Паспорт сборки отсутствует или повреждён"));
    }
    let bytes = fs::read(path).map_err(unreadable)?;
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(passport)) => Ok(passport),
        _ => Err(invalid("Паспорт сборки повреждён")),
    }
}

fn text_field<'a>(passport: &'a Map<String, Value>, key: &str) -> io::Result<&'a str> {
    passport
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("Паспорт сборки не содержит обязательное поле"))
}

fn lowercase_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

// Both executables retain a build marker, so mixing a clean packer with
// binaries from an earlier build cannot pass the release check by mistake.
pub fn retain_revision() {
    std::hint::black_box(concat!(
        "DroidHub.source.v1:",
        env!("DROIDHUB_SOURCE_COMMIT"),
        ":",
        env!("DROIDHUB_SOURCE_CHANGED"),
        ":",
        env!("CARGO_PKG_VERSION"),
        ":",
        env!("DROIDHUB_BUILD_PROFILE"),
        "!"
    ));
}

fn sha256(path: &Path, revision: Option<&str>, version: &str) -> io::Result<String> {
    let mut file = fs::File::open(path).map_err(unreadable)?;
    let mut hasher = Sha256::new();
    let marker = revision.map(|id| format!("DroidHub.source.v1:{id}:false:{version}:release!"));
    let mut found = marker.is_none();
    let mut carry = 0;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer[carry..]).map_err(unreadable)?;
        if count == 0 {
            break;
        }
        let end = carry + count;
        hasher.update(&buffer[carry..end]);
        if let Some(tag) = marker.as_ref().filter(|_| !found) {
            found = buffer[..end]
                .windows(tag.len())
                .any(|w| w == tag.as_bytes());
            carry = end.min(tag.len() - 1);
            buffer.copy_within(end - carry..end, 0);
        }
    }
    if !found {
        return Err(invalid(
            "Программа собрана из другой ревизии или с локальными изменениями.",
        ));
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(target_os = "macos")]
fn run(tool: &Path, args: &[&std::ffi::OsStr], failure: &str) -> io::Result<()> {
    use std::process::{Command, Stdio};
    let status = Command::new(tool)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| io::Error::other("Не удалось запустить системную утилиту проверки"))?;
    if status.success() {
        Ok(())
    } else {
        Err(invalid(failure))
    }
}

#[cfg(any(target_os = "macos", test))]
fn validate_info(info: &Value, version: &str) -> io::Result<()> {
    if info["CFBundleIdentifier"] != BUNDLE_ID
        || info["CFBundleExecutable"] != EXECUTABLE
        || info["CFBundleVersion"] != version
        || info["CFBundleShortVersionString"] != version
    {
        return Err(invalid(
            "Проверьте имя, идентификатор и версию в Info.plist",
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn verify_mac(
    root: &Path,
    binaries: &[std::path::PathBuf],
    require_signature: bool,
    version: &str,
) -> io::Result<()> {
    use std::ffi::OsStr;
    let plist = root.join("Contents/Info.plist");
    let metadata = fs::symlink_metadata(&plist).map_err(unreadable)?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_PLIST {
        return Err(invalid("Info.plist отсутствует или повреждён"));
    }
    let parsed = std::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", "--"])
        .arg(&plist)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|_| invalid("Не удалось запустить plutil"))?;
    if !parsed.status.success() {
        return Err(invalid("Ошибка формата Info.plist"));
    }
    validate_info(
        &serde_json::from_slice(&parsed.stdout).map_err(|_| invalid("Повреждён Info.plist"))?,
        version,
    )?;
    for binary in binaries {
        run(
            Path::new(LIPO),
            &[
                binary.as_os_str(),
                OsStr::new("-verify_arch"),
                OsStr::new("arm64"),
            ],
            "Архитектура исполняемого файла неверна",
        )?;
    }
    if require_signature {
        run(
            Path::new(CODESIGN),
            &[
                OsStr::new("--verify"),
                OsStr::new("--deep"),
                OsStr::new("--strict"),
                root.as_os_str(),
            ],
            "Цифровая подпись пакета недействительна",
        )?;
    }
    Ok(())
}

pub fn verify(root: &Path, require_signature: bool) -> io::Result<Value> {
    verify_impl(root, require_signature, None, VERSION)
}

pub fn verify_release(root: &Path, commit: &str) -> io::Result<Value> {
    verify_impl(root, cfg!(target_os = "macos"), Some(commit), VERSION)
}

fn check_revision(passport: &Map<String, Value>, expected: &str) -> io::Result<()> {
    if expected.len() != 40
        || !expected
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || passport.get("schema").and_then(Value::as_u64) != Some(1)
        || passport.get("commit").and_then(Value::as_str) != Some(expected)
        || passport
            .get("tracked_source_modified")
            .and_then(Value::as_bool)
            != Some(false)
        || passport.get("profile").and_then(Value::as_str) != Some("release")
    {
        return Err(invalid(
            "Для выпуска требуется сборка release из указанного чистого коммита.",
        ));
    }
    Ok(())
}

fn verify_impl(
    root: &Path,
    require_signature: bool,
    revision: Option<&str>,
    version: &str,
) -> io::Result<Value> {
    if require_signature && !cfg!(target_os = "macos") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Проверка подписи поддерживается только в macOS",
        ));
    }
    let metadata = fs::symlink_metadata(root).map_err(unreadable)?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
        return Err(invalid("Указанный путь не является каталогом пакета"));
    }
    walk(root, 0, &mut 4096)?;
    let binaries = binary_directory(root);
    let resources = resources_directory(root);
    if !binaries.is_dir() || !resources.is_dir() {
        return Err(invalid("Структура пакета неверна"));
    }
    let passport = read_passport(&resources.join("build.json"))?;
    if let Some(commit) = revision {
        check_revision(&passport, commit)?;
    }
    if text_field(&passport, "version")? != version {
        return Err(invalid("Версия сборки не совпадает с версией программы"));
    }
    if text_field(&passport, "os")? != env::consts::OS {
        return Err(invalid(
            "Сборка предназначена для другой операционной системы",
        ));
    }
    let arch = text_field(&passport, "arch")?;
    if arch != env::consts::ARCH {
        return Err(invalid("Сборка предназначена для другой архитектуры"));
    }
    #[cfg(target_os = "macos")]
    {
        if !matches!(arch, "aarch64" | "arm64") {
            return Err(invalid("Сборка предназначена для другой архитектуры"));
        }
    }
    let profile = text_field(&passport, "profile")?;
    if !matches!(profile, "debug" | "release") {
        return Err(invalid("Неизвестный профиль сборки"));
    }
    let files = passport
        .get("files")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("Паспорт сборки не содержит размеров файлов"))?;
    let hashes = passport
        .get("sha256")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("Паспорт сборки не содержит контрольных сумм"))?;
    let tools = resources.join("tools");
    let bundled = passport.contains_key("tools");
    if bundled || tools.try_exists()? {
        if !cfg!(target_os = "macos") || !bundled || passport["tools"] != tool_manifest(&tools)? {
            return Err(invalid("Инструменты не совпадают с паспортом сборки"));
        }
    }
    let names = program_names();
    let sealed = passport.contains_key("macos_seal");
    if sealed && (!cfg!(target_os = "macos") || passport["macos_seal"] != "codesign-v1") {
        return Err(invalid("Неизвестный формат подписи"));
    }
    let require_signature = require_signature || sealed;
    let count = names.len() - usize::from(sealed);
    if files.len() != count || hashes.len() != count {
        return Err(invalid("Паспорт сборки содержит неверный список файлов"));
    }
    #[cfg(target_os = "macos")]
    let mut checked = Vec::with_capacity(names.len());
    for name in &names {
        let path = binaries.join(name);
        let metadata = fs::symlink_metadata(&path).map_err(unreadable)?;
        if !metadata.file_type().is_file() {
            return Err(invalid(
                "Обязательный файл сборки отсутствует или не является обычным файлом",
            ));
        }
        let actual = sha256(&path, revision, version)?;
        if !(sealed && name == "droidhub") {
            let size = files
                .get(name)
                .and_then(Value::as_u64)
                .ok_or_else(|| invalid("Паспорт сборки содержит неверный список файлов"))?;
            let expected = hashes
                .get(name)
                .and_then(Value::as_str)
                .filter(|value| lowercase_hex_64(value))
                .ok_or_else(|| invalid("Паспорт сборки содержит некорректную контрольную сумму"))?;
            if metadata.len() != size {
                return Err(invalid("Размер файла не совпадает с паспортом"));
            }
            if actual != expected {
                return Err(invalid("Содержимое файла не совпадает с паспортом"));
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                return Err(invalid("Исполняемый файл не имеет прав на запуск"));
            }
        }
        #[cfg(target_os = "macos")]
        {
            checked.push(path);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if bundled {
            checked.extend(
                MAC_TOOLS
                    .iter()
                    .filter(|n| **n != "scrcpy-server")
                    .map(|n| tools.join(n)),
            );
        }
        verify_mac(root, &checked, require_signature, version)?;
    }
    Ok(serde_json::json!({
        "ok": true,
        "version": version,
        "os": env::consts::OS,
        "arch": env::consts::ARCH,
        "profile": profile,
        "signature_checked": cfg!(target_os = "macos") && require_signature,
        "files_verified": names.len() + if bundled {MAC_TOOLS.len()} else {0},
        "revision_verified": revision.is_some(),
    }))
}

#[test]
fn revision_marker_crosses_read_boundary_without_changing_digest() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("bin");
    let id = "b".repeat(40);
    let mut bytes = vec![0; 65530];
    bytes.extend(format!("DroidHub.source.v1:{id}:false:{VERSION}:release!").as_bytes());
    bytes.extend(vec![1; 90000]);
    fs::write(&file, &bytes).unwrap();
    assert_eq!(
        sha256(&file, Some(&id), VERSION).unwrap(),
        format!("{:x}", Sha256::digest(&bytes))
    );
    assert!(sha256(&file, Some(&"a".repeat(40)), VERSION).is_err());
}

#[test]
fn release_needs_exact_clean_revision_and_release_profile() {
    let sha = "a".repeat(40);
    let mut data = serde_json::json!({"schema":1,"commit":sha,"tracked_source_modified":false,"profile":"release"});
    let check = |v: &Value, id: &str| check_revision(v.as_object().unwrap(), id).is_ok();
    assert!(check(&data, &sha));
    assert!(!check(&data, &"b".repeat(40)));
    for (field, bad) in [
        ("profile", serde_json::json!("debug")),
        ("schema", serde_json::json!(2)),
        ("tracked_source_modified", serde_json::json!(true)),
        ("tracked_source_modified", Value::Null),
        ("commit", Value::Null),
    ] {
        let mut v = data.clone();
        v[field] = bad;
        assert!(!check(&v, &sha));
        v.as_object_mut().unwrap().remove(field);
        assert!(!check(&v, &sha));
    }
    for invalid in ["short", "", &"z".repeat(40)] {
        data["commit"] = invalid.into();
        assert!(!check(&data, invalid));
    }
}

#[cfg(target_os = "macos")]
pub fn signed_release(root: &Path, identity: &str, expected: Option<&str>) -> io::Result<Value> {
    use std::ffi::OsStr;
    if identity.len() != 40 || !identity.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(invalid("Нужен отпечаток сертификата из 40 символов"));
    }
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(invalid("Нужен каталог приложения"));
    }
    walk(root, 0, &mut 4096)?;
    let passport = read_passport(&resources_directory(root).join("build.json"))?;
    let version = text_field(&passport, "version")?;
    if version.len() > 32
        || version.split('.').count() != 3
        || !version
            .split('.')
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(invalid("Недопустимая версия"));
    }
    let commit = text_field(&passport, "commit")?;
    if expected.is_some_and(|id| id != commit) {
        return Err(invalid("Коммит не совпадает"));
    }
    verify_impl(root, true, Some(commit), version)?;
    let requirement = format!(r#"=identifier "{BUNDLE_ID}" and certificate leaf = H"{identity}""#);
    run(
        Path::new(CODESIGN),
        &[
            OsStr::new("--verify"),
            OsStr::new("--deep"),
            OsStr::new("--strict"),
            OsStr::new("-R"),
            OsStr::new(&requirement),
            root.as_os_str(),
        ],
        "Подпись не соответствует сертификату владельца",
    )?;
    Ok(
        serde_json::json!({"version":version,"commit":commit,"passport":passport,
        "executable":sha256(&binary_directory(root).join(EXECUTABLE),None,version)?}),
    )
}
#[cfg(target_os = "macos")]
pub fn sign_package(
    root: &Path,
    identity: &str,
    keychain: Option<&Path>,
    commit: &str,
) -> io::Result<()> {
    use std::process::{Command, Stdio};
    if identity.len() != 40
        || !identity.bytes().all(|c| c.is_ascii_hexdigit())
        || keychain.is_some_and(|p| !p.is_absolute() || !p.is_file())
    {
        return Err(invalid(
            "Проверьте отпечаток сертификата и путь к связке ключей",
        ));
    }
    verify_impl(root, false, Some(commit), VERSION)?;
    let sign = |p: &Path| -> io::Result<()> {
        let mut cmd = Command::new(CODESIGN);
        cmd.args(["--force", "--sign", identity]);
        if let Some(keychain) = keychain {
            cmd.arg("--keychain").arg(keychain);
        }
        if !cmd
            .arg(p)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success()
        {
            return Err(invalid("Ошибка подписи приложения"));
        }
        Ok(())
    };
    let core = binary_directory(root).join("droidhub-core");
    sign(&core)?;
    let tools_dir = resources_directory(root).join("tools");
    let signed_tools = if tools_dir.try_exists()? {
        for name in MAC_TOOLS {
            if name != "scrcpy-server" {
                sign(&tools_dir.join(name))?;
            }
        }
        Some(tool_manifest(&tools_dir)?)
    } else {
        None
    };
    let path = resources_directory(root).join("build.json");
    let mut passport = Value::Object(read_passport(&path)?);
    // The main Mach-O seals build.json itself. Including its signed hash
    // inside that resource would invalidate the signature on every rewrite.
    passport["macos_seal"] = "codesign-v1".into();
    passport["files"] = serde_json::json!({"droidhub-core":core.metadata()?.len()});
    passport["sha256"] = serde_json::json!({"droidhub-core":sha256(&core,Some(commit),VERSION)?});
    if let Some(tools) = signed_tools {
        passport["tools"] = tools;
    }
    fs::write(path, serde_json::to_vec_pretty(&passport)?)?;
    sign(root)?;
    signed_release(root, identity, Some(commit))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn package_root(dir: &Path) -> PathBuf {
        dir.join(if env::consts::OS == "macos" {
            "DroidHub.app"
        } else {
            "package"
        })
    }

    fn binary_dir(root: &Path) -> PathBuf {
        binary_directory(root)
    }

    fn passport_path(root: &Path) -> PathBuf {
        resources_directory(root).join("build.json")
    }

    fn digest(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        format!("{:x}", hasher.finalize())
    }

    fn binary() -> Vec<u8> {
        #[cfg(target_os = "macos")]
        let data = fs::read(env::current_exe().unwrap()).unwrap();
        #[cfg(not(target_os = "macos"))]
        let data = b"DroidHub test binary".to_vec();
        data
    }

    fn plist(version: &str, bundle_id: &str, executable: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{bundle_id}</string>
<key>CFBundleExecutable</key><string>{executable}</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
<key>CFBundleVersion</key><string>{version}</string>
</dict></plist>"#
        )
    }

    fn build(dir: &Path, version: &str, profile: &str) -> PathBuf {
        let root = package_root(dir);
        let binaries = binary_dir(&root);
        let resources = resources_directory(&root);
        let mac = env::consts::OS == "macos";
        fs::create_dir_all(&binaries).unwrap();
        fs::create_dir_all(&resources).unwrap();
        let data = binary();
        let mut files = serde_json::Map::new();
        let mut hashes = serde_json::Map::new();
        for name in program_names() {
            let path = binaries.join(&name);
            fs::write(&path, &data).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let _ = files.insert(name.clone(), (data.len() as u64).into());
            let _ = hashes.insert(name, digest(&data).into());
        }
        let passport = serde_json::json!({
            "version": version,
            "os": env::consts::OS,
            "arch": env::consts::ARCH,
            "profile": profile,
            "files": files,
            "sha256": hashes,
        });
        fs::write(
            resources.join("build.json"),
            serde_json::to_vec_pretty(&passport).unwrap(),
        )
        .unwrap();
        if mac {
            fs::write(
                root.join("Contents/Info.plist"),
                plist(VERSION, "site.molokohub.droidhub.native", "droidhub"),
            )
            .unwrap();
        }
        root
    }

    fn patch(root: &Path, change: impl FnOnce(&mut serde_json::Map<String, Value>)) {
        let path = passport_path(root);
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        change(value.as_object_mut().unwrap());
        fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    }

    fn arm64_test_host() -> bool {
        !cfg!(target_os = "macos") || env::consts::ARCH == "aarch64"
    }

    #[test]
    fn accepts_valid_package() {
        if !arm64_test_host() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        let result = verify(&root, false).unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["version"], VERSION);
        assert_eq!(result["os"], env::consts::OS);
        assert_eq!(result["arch"], env::consts::ARCH);
        assert_eq!(result["profile"], "release");
        assert_eq!(result["signature_checked"], false);
        assert_eq!(result["files_verified"].as_u64(), Some(2));
    }

    #[test]
    fn rejects_missing_binary() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        fs::remove_file(binary_dir(&root).join(&program_names()[1])).unwrap();
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_same_size_substitution() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        let path = binary_dir(&root).join(&program_names()[0]);
        let mut data = fs::read(&path).unwrap();
        data[0] ^= 0xff;
        fs::write(&path, &data).unwrap();
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_wrong_version() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), "0.0.0", "release");
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_wrong_os() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        let other = if env::consts::OS == "linux" {
            "windows"
        } else {
            "linux"
        };
        patch(&root, |passport| {
            let _ = passport.insert("os".to_owned(), other.into());
        });
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_wrong_arch() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        patch(&root, |passport| {
            let _ = passport.insert("arch".to_owned(), "mips".into());
        });
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_wrong_profile() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        patch(&root, |passport| {
            let _ = passport.insert("profile".to_owned(), "custom".into());
        });
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_missing_passport() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        fs::remove_file(passport_path(&root)).unwrap();
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_corrupt_passport() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        fs::write(passport_path(&root), b"{").unwrap();
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_passport_without_checksums() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        patch(&root, |passport| {
            let _ = passport.remove("sha256");
        });
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_uppercase_hash() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        let name = program_names()[0].clone();
        patch(&root, |passport| {
            let hashes = passport.get_mut("sha256").unwrap().as_object_mut().unwrap();
            let _ = hashes.insert(name, "A".repeat(64).into());
        });
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_wrong_hash() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        let name = program_names()[0].clone();
        patch(&root, |passport| {
            let hashes = passport.get_mut("sha256").unwrap().as_object_mut().unwrap();
            let _ = hashes.insert(name, "0".repeat(64).into());
        });
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_wrong_size() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        let name = program_names()[0].clone();
        patch(&root, |passport| {
            let files = passport.get_mut("files").unwrap().as_object_mut().unwrap();
            let size = files.get(&name).and_then(Value::as_u64).unwrap();
            let _ = files.insert(name, (size + 1).into());
        });
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_unknown_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        patch(&root, |passport| {
            let files = passport.get_mut("files").unwrap().as_object_mut().unwrap();
            let _ = files.insert("extra".to_owned(), 1.into());
            let hashes = passport.get_mut("sha256").unwrap().as_object_mut().unwrap();
            let _ = hashes.insert("extra".to_owned(), "0".repeat(64).into());
        });
        assert!(verify(&root, false).is_err());
    }

    #[test]
    fn rejects_non_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        fs::write(&file, b"x").unwrap();
        assert!(verify(&file, false).is_err());
        assert!(verify(&dir.path().join("missing"), false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        std::os::unix::fs::symlink(
            binary_dir(&root).join(&program_names()[0]),
            root.join("link"),
        )
        .unwrap();
        assert!(verify(&root, false).is_err());
        let link = dir.path().join("root-link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(verify(&link, false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_binary_without_execute_permission() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        let path = binary_dir(&root).join(&program_names()[0]);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(verify(&root, false).is_err());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn signature_is_unsupported_off_macos() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        assert_eq!(
            verify(&root, true).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }

    #[test]
    fn checks_info_types_and_versions() {
        let info = serde_json::json!({"CFBundleIdentifier":BUNDLE_ID,"CFBundleExecutable":EXECUTABLE,
            "CFBundleShortVersionString":VERSION,"CFBundleVersion":VERSION});
        validate_info(&info, VERSION).unwrap();
        for field in info.as_object().unwrap().keys() {
            let mut changed = info.clone();
            changed[field] = Value::Null;
            assert!(validate_info(&changed, VERSION).is_err());
            changed[field] = "other".into();
            assert!(validate_info(&changed, VERSION).is_err());
        }
    }

    #[test]
    fn excessive_directory_depth_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        fs::create_dir_all(root.join("a/".repeat(18))).unwrap();
        assert!(verify(&root, false).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_rejects_wrong_bundle_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        let path = root.join("Contents/Info.plist");
        fs::write(
            &path,
            plist(VERSION, "site.molokohub.droidhub.other", "droidhub"),
        )
        .unwrap();
        assert!(verify(&root, false).is_err());
        fs::write(
            &path,
            plist("0.0.0", "site.molokohub.droidhub.native", "droidhub"),
        )
        .unwrap();
        assert!(verify(&root, false).is_err());
        fs::write(
            &path,
            plist(VERSION, "site.molokohub.droidhub.native", "Other"),
        )
        .unwrap();
        assert!(verify(&root, false).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_requires_valid_signature() {
        if !arm64_test_host() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = build(dir.path(), VERSION, "release");
        assert!(verify(&root, true).is_err());
    }
}
