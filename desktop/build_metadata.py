"""Паспорт собранного Desktop и комплектных инструментов."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tomllib
from importlib.metadata import version
from pathlib import Path

from desktop import __version__

MANIFEST_NAME = "desktop-build.json"


def _output(command: list[str], cwd: Path) -> str:
    return subprocess.check_output(
        command, cwd=cwd, text=True, encoding="utf-8", errors="replace",
        stderr=subprocess.STDOUT, timeout=15,
    ).strip()


def _tool_version(path: Path, pattern: str) -> str:
    output = _output([str(path), "--version"], path.parent)
    match = re.search(pattern, output, re.MULTILINE)
    if match is None:
        raise ValueError(f"Не удалось определить версию {path.name}.")
    return match[1]


def _check_project_version(repo: Path) -> None:
    with (repo / "pyproject.toml").open("rb") as source:
        project_version = tomllib.load(source)["project"]["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", __version__) or project_version != __version__:
        raise ValueError("Версия приложения и проекта в pyproject.toml должны совпадать.")


def write_build_metadata(repo: Path, tools_dir: Path, work_dir: Path, *, exe: str = "") -> Path:
    _check_project_version(repo)
    commit = _output(["git", "rev-parse", "--verify", "HEAD"], repo)
    dirty = bool(_output(["git", "status", "--porcelain", "--untracked-files=no"], repo))
    adb = tools_dir / f"adb{exe}"
    scrcpy = tools_dir / f"scrcpy{exe}"
    with (tools_dir / "scrcpy-server").open("rb") as server:
        server_sha256 = hashlib.file_digest(server, "sha256").hexdigest()
    data = {
        "schema": 1,
        "version": __version__,
        "commit": commit,
        "tracked_source_modified": dirty,
        "python": ".".join(map(str, sys.version_info[:3])),
        "pyinstaller": version("PyInstaller"),
        "tools": {
            "adb": _tool_version(adb, r"^Version ([^\r\n ]+)"),
            "scrcpy": _tool_version(scrcpy, r"^scrcpy ([0-9][^\r\n ]*)"),
            "scrcpy_server_sha256": server_sha256,
        },
    }
    manifest = work_dir / MANIFEST_NAME
    manifest.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return manifest


def verify_build_metadata(manifest: Path, repo: Path, *, tag: str | None = None) -> str:
    _check_project_version(repo)
    data = json.loads(manifest.read_text(encoding="utf-8"))
    commit = _output(["git", "rev-parse", "--verify", "HEAD"], repo)
    if (
        not isinstance(data, dict) or data.get("schema") != 1
        or data.get("version") != __version__ or data.get("commit") != commit
        or data.get("tracked_source_modified") is not False
    ):
        raise ValueError("Паспорт сборки не совпадает с версией и чистым коммитом исходников.")
    if tag is not None:
        if tag != f"v{__version__}":
            raise ValueError("Имя тега выпуска не совпадает с версией сборки.")
        tagged_commit = _output(["git", "rev-parse", "--verify", f"refs/tags/{tag}^{{commit}}"], repo)
        if tagged_commit != commit:
            raise ValueError("Тег выпуска указывает на другой коммит.")
    return __version__


def installed_build_metadata() -> str | None:
    root = getattr(sys, "_MEIPASS", None)
    if root is None:
        return None
    return (Path(root) / MANIFEST_NAME).read_text(encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description="Проверить паспорт сборки DroidHub Desktop.")
    parser.add_argument("manifest", type=Path)
    args = parser.parse_args()
    tag = os.environ.get("GITHUB_REF_NAME", "") if os.environ.get("GITHUB_REF_TYPE") == "tag" else None
    try:
        print(verify_build_metadata(args.manifest, Path(__file__).resolve().parent.parent, tag=tag))
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        parser.exit(1, f"Ошибка проверки паспорта сборки: {exc}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
