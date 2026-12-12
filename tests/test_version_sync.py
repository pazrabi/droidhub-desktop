"""Тесты синхронизации и формата версии DroidHub Desktop."""

from __future__ import annotations

from pathlib import Path
import re
import tomllib

import desktop

ROOT = Path(__file__).resolve().parents[1]
SEMVER_XYZ_RE = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")


def test_desktop_version_matches_pyproject() -> None:
    """Проверяет, что desktop.__version__ совпадает с версией в pyproject.toml."""
    pyproject_data = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))
    pyproject_version = pyproject_data["project"]["version"]
    assert desktop.__version__ == pyproject_version

    init_text = (ROOT / "desktop" / "__init__.py").read_text(encoding="utf-8")
    expected_line = f'__version__ = "{pyproject_version}"'
    assert init_text.count(expected_line) == 1


def test_desktop_version_is_semver_xyz() -> None:
    """Проверяет, что версия приложения имеет строгий формат semver X.Y.Z."""
    assert SEMVER_XYZ_RE.fullmatch(desktop.__version__) is not None
