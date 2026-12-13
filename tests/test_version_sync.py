"""Тесты синхронизации и формата версии DroidHub Desktop."""

from __future__ import annotations

from pathlib import Path
import re
import tomllib

import desktop

ROOT = Path(__file__).resolve().parents[1]
SEMVER_XYZ_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$", re.ASCII)


def test_desktop_version_matches_pyproject() -> None:
    """Проверяет, что desktop.__version__ совпадает с версией в pyproject.toml."""
    pyproject_text = (ROOT / "pyproject.toml").read_text(encoding="utf-8")
    pyproject_data = tomllib.loads(pyproject_text)
    pyproject_version = pyproject_data["project"]["version"]
    assert desktop.__version__ == pyproject_version

    # Пометка E2E-проверки T3 review-and-release: оба файла должны содержать ровно одну строку версии для agent-release.py bump.
    init_text = (ROOT / "desktop" / "__init__.py").read_text(encoding="utf-8")
    assert init_text.count(f'__version__ = "{pyproject_version}"') == 1
    assert pyproject_text.count(f'version = "{pyproject_version}"') == 1


def test_desktop_version_is_semver_xyz() -> None:
    """Проверяет, что версия приложения имеет строгий формат semver X.Y.Z."""
    assert SEMVER_XYZ_RE.fullmatch(desktop.__version__) is not None


def test_semver_regex_rejects_non_ascii_digits_and_invalid_formats() -> None:
    """Проверяет, что шаблон принимает только ASCII semver X.Y.Z и отклоняет не-ASCII цифры."""
    assert SEMVER_XYZ_RE.fullmatch("1٢.0.59") is None
    assert SEMVER_XYZ_RE.fullmatch("01.0.59") is None
    assert SEMVER_XYZ_RE.fullmatch("1.0") is None
    assert SEMVER_XYZ_RE.fullmatch("v1.0.59") is None
    assert SEMVER_XYZ_RE.fullmatch("1.0.59-rc1") is None
    assert SEMVER_XYZ_RE.fullmatch("0.0.1") is not None
