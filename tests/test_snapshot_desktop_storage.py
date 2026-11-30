"""Focused tests for scripts/snapshot_desktop_storage.py."""

from __future__ import annotations

from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import stat
import subprocess
import sys
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

from scripts.snapshot_desktop_storage import (
    MAX_ERROR_LENGTH,
    StorageOutputExistsError,
    StorageSourceError,
    StorageSymlinkError,
    StorageValidationError,
    restore,
    snapshot,
)

VALID_LINKS_HASH = "0123456789abcdef" * 4
VALID_LINKS_NAME = f"links_{VALID_LINKS_HASH}.json"


def _init_script_runs_wal(path: Path) -> sqlite3.Connection:
    conn = sqlite3.connect(str(path))
    conn.execute("PRAGMA journal_mode=WAL;")
    conn.execute(
        """
        CREATE TABLE runs (
            run_id TEXT PRIMARY KEY,
            scenario TEXT NOT NULL,
            request_id TEXT NOT NULL,
            params TEXT NOT NULL,
            parent_run_id TEXT,
            status TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        """
    )
    conn.execute(
        """
        CREATE TABLE run_targets (
            run_id TEXT NOT NULL,
            device_id TEXT NOT NULL,
            ord INTEGER NOT NULL,
            status TEXT NOT NULL,
            result TEXT,
            PRIMARY KEY (run_id, device_id)
        );
        """
    )
    conn.commit()
    return conn


def _init_network_profiles_v1_wal(path: Path) -> sqlite3.Connection:
    conn = sqlite3.connect(str(path))
    conn.execute("PRAGMA journal_mode=WAL;")
    conn.execute(
        """
        CREATE TABLE proxy_state (
            serial TEXT PRIMARY KEY,
            original TEXT NOT NULL,
            confirmed TEXT NOT NULL,
            requested TEXT,
            action TEXT NOT NULL,
            operation_id TEXT NOT NULL,
            transport_id TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        """
    )
    conn.execute("PRAGMA user_version = 1;")
    conn.commit()
    return conn


def _init_network_profiles_v2_wal(path: Path) -> sqlite3.Connection:
    conn = _init_network_profiles_v1_wal(path)
    conn.execute(
        """
        CREATE TABLE http_proxy_profiles (
            name TEXT PRIMARY KEY,
            endpoint TEXT NOT NULL
        );
        """
    )
    conn.execute("PRAGMA user_version = 2;")
    conn.commit()
    return conn


def _run_cli(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "scripts/snapshot_desktop_storage.py", *args],
        capture_output=True,
        text=True,
        cwd=str(REPO_ROOT),
    )


class TestSnapshotDesktopStorage(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="test_desktop_storage_")
        self.tmp_path = Path(self._tmp.name)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _populate_full_source(self, src: Path, *, hub_url: str = "http://127.0.0.1:8080") -> tuple[sqlite3.Connection, sqlite3.Connection]:
        src.mkdir(parents=True, exist_ok=True)
        (src / "device-groups.json").write_text(json.dumps({"groups": {"g1": ["dev1"]}}), encoding="utf-8")
        (src / "device-aliases.json").write_text(json.dumps({"aliases": {"dev1": "Pixel"}}), encoding="utf-8")
        (src / "hub_connection.json").write_text(
            json.dumps({"url": hub_url, "connect_on_startup": True}),
            encoding="utf-8",
        )
        (src / VALID_LINKS_NAME).write_text(json.dumps({"links": {"usb-1": "dev1"}}), encoding="utf-8")

        # Ignored files: credentials, keychain, unknown files, invalid link hash, subdirs
        (src / "credentials.json").write_text('{"token": "SECRET_TOKEN"}', encoding="utf-8")
        (src / "droidhub.keychain").write_text("SECRET_KEYCHAIN", encoding="utf-8")
        (src / "notes.txt").write_text("ignore me", encoding="utf-8")
        (src / f"links_{'A' * 64}.json").write_text('{"links": {}}', encoding="utf-8")
        (src / "extra_dir").mkdir()

        runs_conn = _init_script_runs_wal(src / "script-runs.sqlite3")
        runs_conn.execute("INSERT INTO runs VALUES ('r1', 'smoke', 'req1', '{}', NULL, 'succeeded', 100)")
        runs_conn.execute("INSERT INTO run_targets VALUES ('r1', 'dev1', 0, 'succeeded', '{\"ok\":true}')")
        runs_conn.commit()

        net_conn = _init_network_profiles_v2_wal(src / "network-profiles.sqlite3")
        net_conn.execute(
            "INSERT INTO proxy_state VALUES ('dev1', ':0', '127.0.0.1:8888', NULL, 'apply', 'op1', 't1', '2026-01-01T00:00:00+00:00')"
        )
        net_conn.execute("INSERT INTO http_proxy_profiles VALUES ('corp', '127.0.0.1:8888')")
        net_conn.commit()
        return runs_conn, net_conn

    def test_snapshot_and_restore_roundtrip_with_live_wal_and_permissions(self) -> None:
        src = self.tmp_path / "src"
        snap = self.tmp_path / "snap"
        restored = self.tmp_path / "restored"

        runs_conn, net_conn = self._populate_full_source(src)
        try:
            snap_summary = snapshot(src, snap)
        finally:
            runs_conn.close()
            net_conn.close()

        self.assertTrue(snap_summary["ok"])
        self.assertEqual(snap_summary["file_count"], 6)
        self.assertEqual(stat.S_IMODE(snap.stat().st_mode), 0o700)

        snap_names = sorted(p.name for p in snap.iterdir())
        expected_names = sorted([
            "device-aliases.json",
            "device-groups.json",
            "hub_connection.json",
            VALID_LINKS_NAME,
            "manifest.json",
            "network-profiles.sqlite3",
            "script-runs.sqlite3",
        ])
        self.assertEqual(snap_names, expected_names)
        for p in snap.iterdir():
            self.assertEqual(stat.S_IMODE(p.stat().st_mode), 0o600)

        # Verify standalone DELETE journal mode on snapshot SQLite files
        for db_name in ("script-runs.sqlite3", "network-profiles.sqlite3"):
            with sqlite3.connect(str(snap / db_name)) as conn:
                mode = conn.execute("PRAGMA journal_mode").fetchone()[0].lower()
                self.assertEqual(mode, "delete")

        restore_summary = restore(snap, restored)
        self.assertTrue(restore_summary["ok"])
        self.assertEqual(restore_summary["file_count"], 6)
        self.assertEqual(stat.S_IMODE(restored.stat().st_mode), 0o700)
        self.assertFalse((restored / "manifest.json").exists())

        for p in restored.iterdir():
            self.assertEqual(stat.S_IMODE(p.stat().st_mode), 0o600)

        with sqlite3.connect(str(restored / "script-runs.sqlite3")) as conn:
            self.assertEqual(conn.execute("SELECT run_id, scenario FROM runs").fetchall(), [("r1", "smoke")])
        with sqlite3.connect(str(restored / "network-profiles.sqlite3")) as conn:
            self.assertEqual(conn.execute("PRAGMA user_version").fetchone()[0], 2)
            self.assertEqual(
                conn.execute("SELECT name, endpoint FROM http_proxy_profiles").fetchall(),
                [("corp", "127.0.0.1:8888")],
            )

    def test_network_profiles_v1_preserved_without_migration(self) -> None:
        src = self.tmp_path / "src_v1"
        snap = self.tmp_path / "snap_v1"
        restored = self.tmp_path / "restored_v1"
        src.mkdir()

        conn = _init_network_profiles_v1_wal(src / "network-profiles.sqlite3")
        conn.execute(
            "INSERT INTO proxy_state VALUES ('dev1', ':0', '10.0.0.1:3128', NULL, 'apply', 'op1', 't1', '2026-01-01T00:00:00+00:00')"
        )
        conn.commit()
        conn.close()

        snapshot(src, snap)
        restore(snap, restored)

        for target_dir in (snap, restored):
            with sqlite3.connect(str(target_dir / "network-profiles.sqlite3")) as check_conn:
                version = check_conn.execute("PRAGMA user_version").fetchone()[0]
                tables = {
                    r[0]
                    for r in check_conn.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall()
                }
                self.assertEqual(version, 1)
                self.assertEqual(tables, {"proxy_state"})

    def test_network_profiles_unsupported_schema_rejected(self) -> None:
        src = self.tmp_path / "src_v3"
        snap = self.tmp_path / "snap_v3"
        src.mkdir()
        conn = _init_network_profiles_v2_wal(src / "network-profiles.sqlite3")
        conn.execute("PRAGMA user_version = 3;")
        conn.commit()
        conn.close()

        with self.assertRaises(StorageValidationError):
            snapshot(src, snap)
        self.assertFalse(snap.exists())

    def test_hub_connection_validation_and_empty_url_preserved(self) -> None:
        src = self.tmp_path / "src_empty_hub"
        snap = self.tmp_path / "snap_empty_hub"
        restored = self.tmp_path / "restored_empty_hub"
        src.mkdir()
        (src / "hub_connection.json").write_text(
            json.dumps({"url": "", "connect_on_startup": False}),
            encoding="utf-8",
        )

        snapshot(src, snap)
        restore(snap, restored)
        loaded = json.loads((restored / "hub_connection.json").read_text(encoding="utf-8"))
        self.assertEqual(loaded, {"url": "", "connect_on_startup": False})

        bad_payloads = [
            {"url": "https://hub.example.com", "connect_on_startup": True, "token": "SECRET_TOK"},
            {"url": "ftp://hub.example.com", "connect_on_startup": True},
            {"url": "https://user:pass@hub.example.com", "connect_on_startup": True},
            {"url": "https://hub.example.com?q=1", "connect_on_startup": True},
            {"url": "https://hub.example.com#frag", "connect_on_startup": True},
            {"url": "https://hub.example.com", "connect_on_startup": "yes"},
            ["not", "a", "dict"],
        ]
        for idx, payload in enumerate(bad_payloads):
            bad_src = self.tmp_path / f"bad_hub_{idx}"
            bad_out = self.tmp_path / f"bad_out_{idx}"
            bad_src.mkdir()
            (bad_src / "hub_connection.json").write_text(json.dumps(payload), encoding="utf-8")
            with self.assertRaises(StorageValidationError):
                snapshot(bad_src, bad_out)
            self.assertFalse(bad_out.exists())

    def test_json_root_must_be_dict(self) -> None:
        src = self.tmp_path / "src_arr"
        out = self.tmp_path / "out_arr"
        src.mkdir()
        (src / "device-groups.json").write_text("[1, 2, 3]", encoding="utf-8")

        with self.assertRaises(StorageValidationError):
            snapshot(src, out)
        self.assertFalse(out.exists())

    def test_duplicate_hub_url_cannot_hide_credentials(self) -> None:
        src = self.tmp_path / "src"
        src.mkdir()
        (src / "hub_connection.json").write_text(
            '{"url":"https://user:secret@hub.example","url":"https://hub.example",'
            '"connect_on_startup":true}', encoding="utf-8"
        )
        out = self.tmp_path / "snapshot"
        with self.assertRaises(StorageValidationError):
            snapshot(src, out)
        self.assertFalse(out.exists())

    def test_restore_rejects_unlisted_sqlite_sidecar(self) -> None:
        src = self.tmp_path / "src"
        src.mkdir()
        with closing(_init_network_profiles_v1_wal(src / "network-profiles.sqlite3")):
            snap = self.tmp_path / "snapshot"
            snapshot(src, snap)
        (snap / "network-profiles.sqlite3-wal").write_bytes(b"unverified data")
        out = self.tmp_path / "restored"
        with self.assertRaises(StorageValidationError):
            restore(snap, out)
        self.assertFalse(out.exists())

    def test_rejects_symlinks_and_existing_output_without_modifying(self) -> None:
        src = self.tmp_path / "src_sym"
        src.mkdir()
        real_file = self.tmp_path / "real.json"
        real_file.write_text("{}", encoding="utf-8")
        os.symlink(real_file, src / "device-aliases.json")

        out = self.tmp_path / "out_sym"
        with self.assertRaises(StorageSymlinkError):
            snapshot(src, out)
        self.assertFalse(out.exists())

        # Symlinked source directory
        sym_src = self.tmp_path / "sym_src"
        os.symlink(src, sym_src)
        with self.assertRaises(StorageSymlinkError):
            snapshot(sym_src, out)

        # Existing output dir must not be overwritten or deleted
        clean_src = self.tmp_path / "clean_src"
        clean_src.mkdir()
        (clean_src / "device-aliases.json").write_text("{}", encoding="utf-8")
        existing_out = self.tmp_path / "existing_out"
        existing_out.mkdir()
        sentinel = existing_out / "keep.txt"
        sentinel.write_text("keep", encoding="utf-8")

        with self.assertRaises(StorageOutputExistsError):
            snapshot(clean_src, existing_out)
        self.assertEqual(sentinel.read_text(encoding="utf-8"), "keep")

        # Broken symlink at output must not be overwritten
        broken_out = self.tmp_path / "broken_out"
        os.symlink(self.tmp_path / "missing_target", broken_out)
        with self.assertRaises(StorageOutputExistsError):
            snapshot(clean_src, broken_out)
        self.assertTrue(os.path.islink(broken_out))

    def test_restore_rejects_tampered_manifest_and_checksum_mismatch(self) -> None:
        src = self.tmp_path / "src_tamper"
        snap = self.tmp_path / "snap_tamper"
        out = self.tmp_path / "out_tamper"
        src.mkdir()
        (src / "device-aliases.json").write_text('{"a": 1}', encoding="utf-8")
        snapshot(src, snap)

        # Tamper data file without updating manifest
        (snap / "device-aliases.json").write_text('{"a": 2}', encoding="utf-8")
        with self.assertRaises(StorageValidationError):
            restore(snap, out)
        self.assertFalse(out.exists())

        # Re-snapshot and tamper manifest itself (updating file hash but not manifest_sha256)
        snap2 = self.tmp_path / "snap_tamper2"
        snapshot(src, snap2)
        manifest_path = snap2 / "manifest.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        manifest["files"][0]["name"] = "credentials.json"
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
        with self.assertRaises(StorageValidationError):
            restore(snap2, out)
        self.assertFalse(out.exists())

        # Missing manifest
        snap3 = self.tmp_path / "snap_no_manifest"
        snapshot(src, snap3)
        (snap3 / "manifest.json").unlink()
        with self.assertRaises(StorageValidationError):
            restore(snap3, out)
        self.assertFalse(out.exists())

    def test_partial_output_cleaned_up_on_mid_snapshot_failure(self) -> None:
        src = self.tmp_path / "src_partial"
        out = self.tmp_path / "out_partial"
        src.mkdir()
        (src / "device-aliases.json").write_text('{"ok": true}', encoding="utf-8")
        (src / "script-runs.sqlite3").write_bytes(b"NOT A SQLITE DB")

        with self.assertRaises(StorageValidationError):
            snapshot(src, out)
        self.assertFalse(os.path.lexists(out))

    def test_cli_snapshot_restore_and_bounded_safe_errors(self) -> None:
        src = self.tmp_path / "cli_src"
        snap = self.tmp_path / "cli_snap"
        restored = self.tmp_path / "cli_restored"
        src.mkdir()
        (src / "hub_connection.json").write_text(
            json.dumps({"url": "https://secret-internal.example.com", "connect_on_startup": True}),
            encoding="utf-8",
        )

        res_snap = _run_cli("snapshot", "--source", str(src), "--output", str(snap), "--json")
        self.assertEqual(res_snap.returncode, 0, res_snap.stderr)
        self.assertNotIn("secret-internal.example.com", res_snap.stdout)
        self.assertTrue(json.loads(res_snap.stdout)["ok"])

        res_res = _run_cli("restore", "--source", str(snap), "--output", str(restored))
        self.assertEqual(res_res.returncode, 0, res_res.stderr)
        self.assertIn("Restore completed:", res_res.stdout)

        # CLI error must not leak secret URL or token values and must be bounded
        bad_src = self.tmp_path / "cli_bad_src"
        bad_out = self.tmp_path / "cli_bad_out"
        bad_src.mkdir()
        secret_url = "https://user:SUPER_SECRET_PASS@secret-host.example.com/" + ("x" * 250)
        (bad_src / "hub_connection.json").write_text(
            json.dumps({"url": secret_url, "connect_on_startup": True}),
            encoding="utf-8",
        )
        res_err = _run_cli("snapshot", "--source", str(bad_src), "--output", str(bad_out))
        self.assertEqual(res_err.returncode, 1)
        self.assertIn("Error:", res_err.stderr)
        self.assertLessEqual(len(res_err.stderr.strip()), MAX_ERROR_LENGTH + len("Error: "))
        self.assertNotIn("SUPER_SECRET_PASS", res_err.stderr)
        self.assertNotIn("secret-host.example.com", res_err.stderr)
        self.assertFalse(bad_out.exists())

    def test_missing_source_directory(self) -> None:
        with self.assertRaises(StorageSourceError):
            snapshot(self.tmp_path / "does_not_exist", self.tmp_path / "out")


if __name__ == "__main__":
    unittest.main()


def test_snapshot_roundtrips_encrypted_vault_bytes(tmp_path):
    source = tmp_path / "source"
    source.mkdir()
    contents = b"DHV1M" + bytes(range(40))
    (source / "vault.dhv").write_bytes(contents)
    backup, restored = tmp_path / "backup", tmp_path / "restored"
    assert snapshot(source, backup)["file_count"] == 1
    assert restore(backup, restored)["file_count"] == 1
    assert (restored / "vault.dhv").read_bytes() == contents
    assert stat.S_IMODE((restored / "vault.dhv").stat().st_mode) == 0o600
