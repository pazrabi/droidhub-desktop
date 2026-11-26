"""Build a native DroidHub.app with the official local scrcpy tools."""

from __future__ import annotations

import argparse
import importlib.util
import json
import platform
import plistlib
import re
import subprocess
import sys
from pathlib import Path

from desktop.build_metadata import write_build_metadata


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scrcpy-dir", required=True, type=Path)
    parser.add_argument("--dist-dir", required=True, type=Path)
    parser.add_argument("--work-dir", required=True, type=Path)
    parser.add_argument("--signing-identity", help="Code signing identity for the application bundle.")
    parser.add_argument("--signing-keychain", type=Path, help="Keychain containing the signing identity.")
    parser.add_argument("--hub-client-library", type=Path, help="Signed Hub XPC client library to bundle.")
    args = parser.parse_args(argv)
    if args.signing_keychain and not args.signing_identity:
        parser.error("--signing-keychain requires --signing-identity.")
    if args.hub_client_library and not re.fullmatch(r"[0-9a-fA-F]{40}", args.signing_identity or ""):
        parser.error("--hub-client-library requires a 40-hex --signing-identity.")

    if platform.system() != "Darwin" or platform.machine() != "arm64":
        parser.error("Use a native arm64 Python on macOS to build DroidHub.app.")

    for module in ("PyInstaller", "PIL", "av", "certifi", "_tkinter"):
        if importlib.util.find_spec(module) is None:
            parser.error(f"Missing build dependency: {module}")

    scrcpy_dir = args.scrcpy_dir.resolve()
    work_dir = args.work_dir.resolve()
    dist_dir = args.dist_dir.resolve()
    for name in ("adb", "scrcpy", "scrcpy-server", "LICENSE"):
        if not (scrcpy_dir / name).is_file():
            parser.error(f"Missing {scrcpy_dir / name}")

    desktop_dir = Path(__file__).resolve().parent
    work_dir.mkdir(parents=True, exist_ok=True)
    hub_assets = []
    if args.hub_client_library:
        library = args.hub_client_library.resolve()
        if not library.is_file() or library.name != "macos_hub_xpc_client.dylib":
            parser.error("--hub-client-library must point to macos_hub_xpc_client.dylib.")
        requirement = (
            '=identifier "site.molokohub.droidhub.hub-xpc-client.v1"'
            f' and certificate leaf = H"{args.signing_identity}"'
        )
        verification = subprocess.run(
            ["/usr/bin/codesign", "--verify", "--strict", "-R", requirement, str(library)],
            check=False,
        )
        if verification.returncode:
            return verification.returncode
        pin = work_dir / "signing-cert.sha1"
        pin.write_text(args.signing_identity.lower(), encoding="ascii")
        hub_assets = ["--add-binary", f"{library}:hub", "--add-data", f"{pin}:hub"]

    try:
        manifest = write_build_metadata(desktop_dir.parent, scrcpy_dir, work_dir)
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        parser.error(f"Не удалось подготовить паспорт сборки: {exc}")
    command = [
        sys.executable, "-m", "PyInstaller",
        "--name", "DroidHub",
        "--onedir", "--windowed", "--noconfirm", "--noupx",
        "--target-architecture", "arm64",
        "--osx-bundle-identifier", "site.molokohub.droidhub",
        "--icon", str(desktop_dir / "packaging" / "icon.icns"),
        "--paths", str(desktop_dir.parent),
        "--runtime-hook", str(desktop_dir / "packaging" / "macos_runtime.py"),
        "--hidden-import", "av",
        "--hidden-import", "certifi",
        "--add-data", f"{manifest}:.",
        "--add-data", f"{desktop_dir / 'packaging' / 'brand_mark.png'}:packaging",
        "--add-binary", f"{scrcpy_dir / 'adb'}:tools",
        "--add-binary", f"{scrcpy_dir / 'scrcpy'}:tools",
        "--add-data", f"{scrcpy_dir / 'scrcpy-server'}:tools",
        "--add-data", f"{scrcpy_dir / 'LICENSE'}:tools",
        *hub_assets,
        "--distpath", str(dist_dir),
        "--workpath", str(work_dir / "build"),
        "--specpath", str(work_dir),
        str(desktop_dir / "main.py"),
    ]
    result = subprocess.run(command, check=False)
    if result.returncode:
        return result.returncode

    bundle = dist_dir / "DroidHub.app"
    plist_path = bundle / "Contents" / "Info.plist"
    build_version = json.loads(manifest.read_text(encoding="utf-8"))["version"]
    with plist_path.open("rb") as source:
        info = plistlib.load(source)
    info["CFBundleShortVersionString"] = info["CFBundleVersion"] = build_version
    with plist_path.open("wb") as destination:
        plistlib.dump(info, destination)

    # PyInstaller signs the nested binaries. Sign the enclosing app with the
    # persistent identity so Keychain can recognize it across updates.
    sign = [
        "/usr/bin/codesign", "--force", "--sign", args.signing_identity or "-",
        "--timestamp=none", "--preserve-metadata=identifier,entitlements,flags",
    ]
    if args.signing_keychain:
        sign.extend(["--keychain", str(args.signing_keychain.resolve())])
    result = subprocess.run([*sign, str(bundle)], check=False)
    if result.returncode:
        return result.returncode
    return subprocess.run(
        ["/usr/bin/codesign", "--verify", "--deep", "--strict", str(bundle)], check=False
    ).returncode


if __name__ == "__main__":
    sys.exit(main())
