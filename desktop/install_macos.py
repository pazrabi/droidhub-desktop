"""Install or roll back the single DroidHub application in ~/Applications."""

from __future__ import annotations

import argparse
from collections.abc import Iterator
from contextlib import contextmanager
import ctypes
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile

from desktop.build_metadata import MANIFEST_NAME

_BUNDLE_ID = "site.molokohub.droidhub"
_LSREGISTER = (
    "/System/Library/Frameworks/CoreServices.framework/Frameworks/"
    "LaunchServices.framework/Support/lsregister"
)


def _exchange(first: Path, second: Path) -> None:
    # macOS renamex_np with RENAME_SWAP exchanges two paths on the same volume.
    rename = ctypes.CDLL(None, use_errno=True).renamex_np
    rename.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint)
    rename.restype = ctypes.c_int
    if rename(os.fsencode(first), os.fsencode(second), 0x00000002) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


def _verify_signature(bundle: Path, identity: str) -> None:
    requirement = f'=identifier "{_BUNDLE_ID}" and certificate leaf = H"{identity}"'
    subprocess.run(["/usr/bin/codesign", "--verify", "--deep", "--strict", "-R", requirement, bundle], check=True)


def _read_manifest(payload: str) -> dict:
    info = json.loads(payload)
    if not isinstance(info, dict) or info.get("tracked_source_modified") is not False:
        raise ValueError("Установка требует сборку из чистого коммита.")
    if not all(isinstance(info.get(field), str) and info[field] for field in ("version", "commit")):
        raise ValueError("В паспорте сборки отсутствует версия или коммит.")
    return info


def _verify(bundle: Path, identity: str) -> dict:
    _verify_signature(bundle, identity)
    exe = bundle / "Contents/MacOS/DroidHub"
    result = subprocess.run([exe, "--build-info"], check=True, capture_output=True, text=True, timeout=20)
    return _read_manifest(result.stdout)


def _hub_available(bundle: Path) -> bool:
    exe = bundle / "Contents/MacOS/DroidHub"
    return subprocess.run(
        [exe, "--check-hub-noninteractive"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        timeout=20,
    ).returncode == 0


def _ensure_closed(bundle: Path) -> None:
    exe = str(bundle / "Contents/MacOS/DroidHub")
    processes = subprocess.check_output(["/bin/ps", "-axo", "command="], text=True)
    if any(line == exe or line.startswith(exe + " ") for line in processes.splitlines()):
        raise RuntimeError("Закройте DroidHub и дождитесь завершения запущенных сценариев перед обновлением.")


@contextmanager
def _lock_installation() -> Iterator[tuple[Path, Path]]:
    import fcntl

    target = Path.home() / "Applications/DroidHub.app"
    target.parent.mkdir(exist_ok=True)
    if target.is_symlink() or (target.exists() and not target.is_dir()):
        raise ValueError("Путь установленного DroidHub должен указывать на обычный .app.")
    storage = target.parent / ".DroidHub-updates.noindex"
    if storage.is_symlink():
        raise ValueError("Каталог резервных сборок не должен быть символической ссылкой.")
    storage.mkdir(mode=0o700, exist_ok=True)
    with (storage / "install.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield target, storage


def _activate(target: Path, info: dict, identity: str, *, check_hub: bool) -> None:
    if _verify(target, identity) != info:
        raise RuntimeError("Установленный пакет отличается от проверенной сборки.")
    if check_hub and not _hub_available(target):
        raise RuntimeError("После замены приложения не удалось подключиться к Hub.")
    subprocess.run([_LSREGISTER, "-f", target], check=True)


def _install(args: argparse.Namespace) -> tuple[Path, dict]:
    from desktop.package_macos import main as build

    with _lock_installation() as (target, storage):
        installed = target.exists()
        if installed:
            _verify(target, args.signing_identity)
            _ensure_closed(target)
            if (target / "Contents/Resources/hub/signing-cert.sha1").is_file() and not args.hub_client_library:
                raise ValueError("Для обновления действующего приложения передайте подписанную библиотеку Hub.")
        check_hub = installed and _hub_available(target)
        stage = Path(tempfile.mkdtemp(prefix="stage-", dir=storage))
        swapped = False
        try:
            candidate = stage / "dist/DroidHub.app"
            options = [
                "--scrcpy-dir", str(args.scrcpy_dir), "--dist-dir", str(candidate.parent),
                "--work-dir", str(stage / "work"), "--signing-identity", args.signing_identity,
            ]
            if args.signing_keychain:
                options += ["--signing-keychain", str(args.signing_keychain)]
            if args.hub_client_library:
                options += ["--hub-client-library", str(args.hub_client_library)]
            if build(options):
                raise RuntimeError("Сборка завершилась ошибкой.")
            info = _verify(candidate, args.signing_identity)
            _ensure_closed(target)
            if installed:
                _exchange(target, candidate)
                swapped = True
            else:
                candidate.rename(target)
            try:
                _activate(target, info, args.signing_identity, check_hub=check_hub)
                if installed:
                    backup = Path(tempfile.mkdtemp(prefix="rollback-", dir=storage))
                    candidate.rename(backup / "DroidHub.app-backup")
                    swapped = False
            except BaseException:
                if installed:
                    _exchange(target, candidate)
                    swapped = False
                    subprocess.run([_LSREGISTER, "-f", target], check=False)
                else:
                    target.rename(candidate)
                raise
        finally:
            if not swapped:
                shutil.rmtree(stage)
    return target, info


def _find_backup(storage: Path, version: str, identity: str) -> tuple[Path, dict]:
    matches = []
    for folder in sorted(storage.glob("rollback-*")):
        backup = folder / "DroidHub.app-backup"
        if folder.is_symlink() or backup.is_symlink() or not backup.is_dir():
            continue
        try:
            with (backup / "Contents/Info.plist").open("rb") as source:
                properties = plistlib.load(source)
        except (OSError, ValueError, plistlib.InvalidFileException):
            continue
        if isinstance(properties, dict) and properties.get("CFBundleShortVersionString") == version:
            _verify_signature(backup, identity)
            # PyInstaller runs the executable after activation at the .app path.
            manifest = backup / "Contents/Resources" / MANIFEST_NAME
            info = _read_manifest(manifest.read_text(encoding="utf-8"))
            if info.get("version") != version:
                raise ValueError("Версия резервной сборки не совпадает с её паспортом.")
            matches.append((backup, info))
    if not matches:
        raise ValueError(f"Резервная сборка DroidHub {version} не найдена.")
    if any(info != matches[0][1] for _, info in matches[1:]):
        raise ValueError(f"Для версии {version} найдены разные резервные сборки.")
    return matches[0]


def _rollback(version: str, identity: str) -> tuple[Path, dict]:
    with _lock_installation() as (target, storage):
        if not target.is_dir():
            raise ValueError("Сначала установите DroidHub.")
        _ensure_closed(target)
        current = _verify(target, identity)
        if current.get("version") == version:
            return target, current
        backup, info = _find_backup(storage, version, identity)
        if (target / "Contents/Resources/hub/signing-cert.sha1").is_file() and not (
            backup / "Contents/Resources/hub/signing-cert.sha1"
        ).is_file():
            raise ValueError("Резервная сборка не содержит подписанный клиент Hub.")
        check_hub = _hub_available(target)
        _ensure_closed(target)
        _exchange(target, backup)
        try:
            _activate(target, info, identity, check_hub=check_hub)
        except BaseException:
            _exchange(target, backup)
            subprocess.run([_LSREGISTER, "-f", target], check=False)
            raise
    return target, info


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--scrcpy-dir", type=Path)
    action.add_argument("--rollback", metavar="VERSION", help="Restore a signed local backup by version.")
    parser.add_argument("--signing-identity", required=True, help="SHA-1 of the local code-signing certificate")
    parser.add_argument("--signing-keychain", type=Path)
    parser.add_argument("--hub-client-library", type=Path)
    args = parser.parse_args(argv)
    if platform.system() != "Darwin" or platform.machine() != "arm64":
        parser.error("Установщик предназначен для macOS arm64.")
    if not re.fullmatch(r"[0-9a-fA-F]{40}", args.signing_identity):
        parser.error("--signing-identity должен содержать 40 шестнадцатеричных символов.")
    if args.rollback is not None and (
        not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", args.rollback) or args.hub_client_library or args.signing_keychain
    ):
        parser.error("--rollback принимает версию в формате X.Y.Z и --signing-identity.")
    try:
        if args.rollback is None:
            target, info = _install(args)
        else:
            target, info = _rollback(args.rollback, args.signing_identity)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
        print(f"Установка DroidHub: {exc}", file=sys.stderr)
        return 1
    print(f"Установлен DroidHub {info['version']} ({info['commit'][:12]}) в {target}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
