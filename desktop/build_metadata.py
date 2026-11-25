"""Паспорт собранного Desktop и комплектных инструментов."""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
import sys
import tomllib
from importlib.metadata import version
from pathlib import Path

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


def write_build_metadata(repo: Path, tools_dir: Path, work_dir: Path, *, exe: str = "") -> Path:
    with (repo / "pyproject.toml").open("rb") as source:
        app_version = tomllib.load(source)["project"]["version"]
    commit = _output(["git", "rev-parse", "--verify", "HEAD"], repo)
    dirty = bool(_output(["git", "status", "--porcelain", "--untracked-files=no"], repo))
    adb = tools_dir / f"adb{exe}"
    scrcpy = tools_dir / f"scrcpy{exe}"
    with (tools_dir / "scrcpy-server").open("rb") as server:
        server_sha256 = hashlib.file_digest(server, "sha256").hexdigest()
    data = {
        "schema": 1,
        "version": app_version,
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


def installed_build_metadata() -> str | None:
    root = getattr(sys, "_MEIPASS", None)
    if root is None:
        return None
    return (Path(root) / MANIFEST_NAME).read_text(encoding="utf-8")
