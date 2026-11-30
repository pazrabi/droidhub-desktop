import json
import plistlib
import sys
from unittest.mock import Mock

import pytest

from desktop import install_macos
from desktop.link_storage import get_default_storage_dir


pytestmark = pytest.mark.skipif(sys.platform != "darwin", reason="Uses macOS atomic directory exchange")


@pytest.fixture
def installation(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path))
    target = tmp_path / "Applications/DroidHub.app"
    backup = target.parent / ".DroidHub-updates.noindex/rollback-old/DroidHub.app-backup"
    for path, version in ((target, "1.0.14"), (backup, "1.0.12")):
        contents = path / "Contents"
        contents.mkdir(parents=True)
        with (contents / "Info.plist").open("wb") as file:
            plistlib.dump({"CFBundleShortVersionString": version}, file)
        resources = contents / "Resources"
        resources.mkdir()
        (resources / install_macos.MANIFEST_NAME).write_text(
            json.dumps({"version": version, "commit": version, "tracked_source_modified": False}),
            encoding="utf-8",
        )

    def verify(path, _identity):
        assert path == target
        return installed_manifest(path)

    monkeypatch.setattr(install_macos, "_verify", verify)
    monkeypatch.setattr(install_macos, "_verify_signature", Mock())
    monkeypatch.setattr(install_macos, "_hub_available", lambda _path: True)
    monkeypatch.setattr(install_macos, "_ensure_closed", Mock())
    register = Mock()
    monkeypatch.setattr(install_macos.subprocess, "run", register)
    return target, backup, register


def installed_manifest(path):
    return json.loads((path / "Contents/Resources" / install_macos.MANIFEST_NAME).read_text(encoding="utf-8"))


def test_rollback_swaps_signed_bundles_without_moving_user_data(installation):
    target, backup, register = installation
    data = get_default_storage_dir()
    data.mkdir(parents=True)
    for filename in ("vault.dhv", "device-groups.json", "script-runs.sqlite3"):
        (data / filename).write_bytes(filename.encode())

    path, info = install_macos._rollback("1.0.12", "certificate")
    assert path == target
    assert info["version"] == "1.0.12"
    install_macos._verify_signature.assert_called_once_with(backup, "certificate")
    assert installed_manifest(backup)["version"] == "1.0.14"
    assert list(target.parent.rglob("*.app")) == [target]
    assert {file.name: file.read_bytes() for file in data.iterdir()} == {
        filename: filename.encode() for filename in ("vault.dhv", "device-groups.json", "script-runs.sqlite3")
    }
    register.assert_called_once_with([install_macos._LSREGISTER, "-f", target], check=True)
    assert install_macos._rollback("1.0.14", "certificate")[1]["version"] == "1.0.14"


def test_rollback_restores_previous_app_if_hub_check_fails(installation, monkeypatch):
    target, backup, register = installation
    monkeypatch.setattr(install_macos, "_hub_available", Mock(side_effect=[True, False]))

    with pytest.raises(RuntimeError, match="подключиться к Hub"):
        install_macos._rollback("1.0.12", "certificate")

    assert installed_manifest(target)["version"] == "1.0.14"
    assert installed_manifest(backup)["version"] == "1.0.12"
    register.assert_called_once_with([install_macos._LSREGISTER, "-f", target], check=False)


def test_rollback_checks_signed_version_before_swap(installation):
    target, backup, register = installation
    (backup / "Contents/Resources" / install_macos.MANIFEST_NAME).write_text(
        json.dumps({"version": "1.0.11", "commit": "old-commit", "tracked_source_modified": False}),
        encoding="utf-8",
    )

    with pytest.raises(ValueError, match="не совпадает"):
        install_macos._rollback("1.0.12", "certificate")

    assert installed_manifest(target)["version"] == "1.0.14"
    register.assert_not_called()
