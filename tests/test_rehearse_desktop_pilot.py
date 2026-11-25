"""Integration tests for scripts/rehearse_desktop_pilot.py."""

from __future__ import annotations

import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

from scripts.audit_desktop_pilot_journal import audit as audit_journal
from scripts.desktop_pilot_soak_report import main as soak_report_main
from scripts.rehearse_desktop_pilot import main as rehearse_main, run_rehearsal


class TestRehearseDesktopPilot(unittest.TestCase):
    """Verify deterministic hardware-free rehearsal, strict report, SQLite audit, and no-overwrite."""

    def setUp(self) -> None:
        self.tmp_dir = tempfile.TemporaryDirectory()
        self.base = Path(self.tmp_dir.name)

    def tearDown(self) -> None:
        self.tmp_dir.cleanup()

    def test_rehearsal_1_2_20_devices_pass_strict_and_audit(self) -> None:
        for count in (1, 2, 20):
            with self.subTest(devices=count):
                out_dir = self.base / f"rehearsal_{count}"
                with (
                    mock.patch("subprocess.run", side_effect=AssertionError("must not call subprocess.run")),
                    mock.patch("subprocess.Popen", side_effect=AssertionError("must not call subprocess.Popen")),
                ):
                    report = run_rehearsal(count, out_dir)

                self.assertTrue(report["synthetic"])
                self.assertFalse(report["hardware_evidence"])
                self.assertEqual(report["measured_scope"], "logic_only")
                self.assertTrue(report["virtual_clock"]["timestamps_are_synthetic"])
                self.assertEqual(report["status"], "pass")
                self.assertEqual(report["devices_count"], count)
                self.assertEqual(len(report["synthetic_devices"]), count)
                self.assertTrue(all(d.startswith("SYNTHETIC-") for d in report["synthetic_devices"]))
                self.assertTrue(report["reconciliation"]["simulated_thresholds_passed"])
                self.assertTrue(report["reconciliation"]["sqlite_audit_matched"])
                self.assertGreaterEqual(report["reconciliation"]["runs_in_jsonl"], 100)
                self.assertGreaterEqual(report["soak_report"]["runs"]["succeeded_runs"], 100)
                self.assertEqual(
                    report["reconciliation"]["runs_in_jsonl"],
                    report["reconciliation"]["runs_in_sqlite"],
                )
                self.assertGreaterEqual(report["soak_report"]["cycles"]["full_cycles"], 20)
                self.assertEqual(report["soak_report"]["cycles"]["unpaired_disconnects"], 0)
                self.assertEqual(report["soak_report"]["cycles"]["unpaired_reconnects"], 0)
                self.assertGreaterEqual(report["soak_report"]["duration"]["duration_sec"], 28800.0)

                jsonl_path = Path(report["artifacts"]["jsonl"])
                db_path = Path(report["artifacts"]["sqlite"])
                soak_path = Path(report["artifacts"]["soak_report"])
                rehearsal_path = Path(report["artifacts"]["rehearsal_report"])

                self.assertTrue(jsonl_path.is_file())
                self.assertTrue(db_path.is_file())
                self.assertTrue(soak_path.is_file())
                self.assertTrue(rehearsal_path.is_file())

                records = [json.loads(line) for line in jsonl_path.read_text(encoding="utf-8").splitlines()]
                self.assertTrue(all(record["synthetic"] is True for record in records))
                self.assertEqual(soak_report_main(["--strict", "--json", str(jsonl_path)]), 1)

                # Verify SQLite audit matches and run_targets count == runs * devices
                audit_code, audit_res = audit_journal(str(jsonl_path), str(db_path))
                self.assertEqual(audit_code, 0)
                self.assertTrue(audit_res["match"])

                conn = sqlite3.connect(str(db_path))
                try:
                    targets_count = conn.execute("SELECT COUNT(*) FROM run_targets").fetchone()[0]
                    failed_devices = conn.execute("SELECT DISTINCT device_id FROM run_targets WHERE status = 'failed'").fetchall()
                finally:
                    conn.close()
                self.assertEqual(targets_count, report["reconciliation"]["runs_in_jsonl"] * count)
                self.assertEqual(failed_devices, [(report["tracked_synthetic_device"],)])

    def test_cli_repeated_run_refuses_overwrite(self) -> None:
        out_dir = self.base / "no_overwrite_dir"
        ret1 = rehearse_main(["--devices", "2", "--output", str(out_dir), "--json"])
        self.assertEqual(ret1, 0)

        report_file = out_dir / "synthetic_rehearsal_report.json"
        original_content = report_file.read_text(encoding="utf-8")

        ret2 = rehearse_main(["--devices", "2", "--output", str(out_dir)])
        self.assertEqual(ret2, 1)
        self.assertEqual(report_file.read_text(encoding="utf-8"), original_content)

    def test_cli_subprocess_invocation_and_loud_synthetic_marking(self) -> None:
        out_dir = self.base / "cli_subproc"
        res = subprocess.run(
            [
                sys.executable,
                "scripts/rehearse_desktop_pilot.py",
                "--devices",
                "1",
                "--output",
                str(out_dir),
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("SYNTHETIC", res.stdout)
        self.assertIn("synthetic=true", res.stdout)
        self.assertIn("logic_only", res.stdout)

        saved = json.loads((out_dir / "synthetic_rehearsal_report.json").read_text(encoding="utf-8"))
        self.assertTrue(saved["synthetic"])
        self.assertFalse(saved["hardware_evidence"])


if __name__ == "__main__":
    unittest.main()
