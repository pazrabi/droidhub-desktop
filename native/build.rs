//! Capture source metadata at compile time. No Git dependency at runtime.
use std::{env, path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_owned())
}

fn source() -> Option<(String, bool)> {
    // Don't attribute an unpacked source archive to an unrelated parent repo.
    if !Path::new(".git").exists()
        && !(Path::new("../.git").exists()
            && git(&["rev-parse", "--show-prefix"])?.as_str() == "native/")
    {
        return None;
    }
    for name in ["HEAD", "index", "packed-refs"] {
        let path = git(&["rev-parse", "--git-path", name])?;
        if Path::new(&path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
        let path = git(&["rev-parse", "--git-path", &branch])?;
        println!("cargo:rerun-if-changed={path}");
    }
    let head = git(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    if head.len() != 40 || !head.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut args = vec!["status", "--porcelain=v1", "--untracked-files=all", "--"];
    args.extend(INPUTS);
    let modified =
        !git(&args)?.is_empty() || git(&["ls-files", "--error-unmatch", "Cargo.toml"]).is_none();
    Some((head, modified))
}
const INPUTS: &[&str] = &[
    "build.rs",
    "brand_mark.png",
    "icon.icns",
    "Cargo.toml",
    "Cargo.lock",
    "src",
    "tests",
    "regions.json",
    "scenarios.json",
    "examples",
];
fn main() {
    // eframe sets the Dock icon at runtime. Use the same artwork as Finder.
    let icons = std::fs::read("icon.icns").unwrap();
    let mut chunks = &icons[8..];
    loop {
        let len = u32::from_be_bytes(chunks[4..8].try_into().unwrap()) as usize;
        assert!(len >= 8 && len <= chunks.len());
        if &chunks[..4] == b"ic08" {
            let out = env::var_os("OUT_DIR").unwrap();
            std::fs::write(Path::new(&out).join("dock.png"), &chunks[8..len]).unwrap();
            break;
        }
        chunks = &chunks[len..];
    }
    println!(
        "cargo:rustc-env=DROIDHUB_BUILD_PROFILE={}",
        env::var("PROFILE").unwrap()
    );
    for input in INPUTS {
        println!("cargo:rerun-if-changed={input}");
    }
    if let Some((commit, modified)) = source() {
        println!("cargo:rustc-env=DROIDHUB_SOURCE_COMMIT={commit}");
        println!("cargo:rustc-env=DROIDHUB_SOURCE_CHANGED={modified}");
    } else {
        println!("cargo:rustc-env=DROIDHUB_SOURCE_COMMIT=");
        println!("cargo:rustc-env=DROIDHUB_SOURCE_CHANGED=unknown");
    }
    let compiler = Command::new(env::var_os("RUSTC").unwrap())
        .arg("--version")
        .output()
        .expect("rustc");
    let version = String::from_utf8_lossy(&compiler.stdout);
    println!(
        "cargo:rustc-env=DROIDHUB_RUSTC={}",
        version.lines().next().unwrap_or("unknown")
    );
}
