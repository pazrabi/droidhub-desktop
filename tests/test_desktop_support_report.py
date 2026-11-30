"""
Tests for desktop/support_report.py

Coverage:
- Valid round-trip (build then write then read-back)
- Synthetic secrets in extra/nested fields are excluded
- Weird/crafted version strings are rejected
- Direct unsafe writer input is rejected (extra keys, secrets)
- Failure leaves no temp file behind
- All major allowlist/boundary paths
"""

from __future__ import annotations

import json
import zipfile
from pathlib import Path

import pytest

from desktop.support_report import build_support_report, write_support_archive


# ---------------------------------------------------------------------------
# Minimal valid fixtures
# ---------------------------------------------------------------------------

VALID_SETUP = {
    "status": "ready",
    "ready_count": 2,
    "unauthorized_count": 0,
    "offline_count": 0,
    "ambiguous_count": 0,
    "unverified_count": 0,
    "other_count": 0,
}

VALID_VERSIONS = {"adb": "1.0.41", "scrcpy": "2.3"}

VALID_RUN = {
    "status": "succeeded",
    "targets": [
        {
            "device_id": "REALME123ABC",
            "status": "succeeded",
            "result": {
                "battery": 85,
                "code": None,
                "step": "check_threshold",
                "last_ok_step": "check_threshold",
                "safe_retry": False,
            },
        },
        {
            "device_id": "REDMI_SECRET_SN",
            "status": "failed",
            "result": {
                "battery": 10,
                "code": "BATTERY_LOW",
                "step": "battery",
                "last_ok_step": "android_version",
                "safe_retry": True,
            },
        },
    ],
}


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------


def _read_zip_json(path: Path) -> dict:
    with zipfile.ZipFile(path) as zf:
        return json.loads(zf.read("diagnostics.json"))


# ---------------------------------------------------------------------------
# Valid round-trip
# ---------------------------------------------------------------------------


class TestValidRoundTrip:
    def test_build_returns_schema_version(self):
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS)
        assert report["schema_version"] == 1

    def test_build_includes_setup_fields(self):
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS)
        s = report["setup"]
        assert s["status"] == "ready"
        assert s["ready_count"] == 2
        assert s["unauthorized_count"] == 0

    def test_build_includes_versions(self):
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS)
        assert report["versions"]["adb"] == "1.0.41"
        assert report["versions"]["scrcpy"] == "2.3"

    def test_build_run_none(self):
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS)
        assert report["run"] is None

    def test_build_with_run(self):
        report = build_support_report(
            setup=VALID_SETUP, versions=VALID_VERSIONS, run=VALID_RUN
        )
        r = report["run"]
        assert r["status"] == "succeeded"
        assert len(r["targets"]) == 2

    def test_device_ids_replaced_with_labels(self):
        report = build_support_report(
            setup=VALID_SETUP, versions=VALID_VERSIONS, run=VALID_RUN
        )
        targets = report["run"]["targets"]
        labels = [t["device_label"] for t in targets]
        assert labels == ["Device 1", "Device 2"]
        raw_text = json.dumps(report)
        assert "REALME123ABC" not in raw_text
        assert "REDMI_SECRET_SN" not in raw_text

    def test_result_fields_preserved(self):
        report = build_support_report(
            setup=VALID_SETUP, versions=VALID_VERSIONS, run=VALID_RUN
        )
        t0 = report["run"]["targets"][0]
        assert t0["result"]["battery"] == 85
        assert t0["result"]["code"] is None
        assert t0["result"]["step"] == "check_threshold"
        assert t0["result"]["safe_retry"] is False

        t1 = report["run"]["targets"][1]
        assert t1["result"]["battery"] == 10
        assert t1["result"]["code"] == "BATTERY_LOW"
        assert t1["result"]["safe_retry"] is True

    def test_write_produces_zip(self, tmp_path):
        report = build_support_report(
            setup=VALID_SETUP, versions=VALID_VERSIONS, run=VALID_RUN
        )
        dest = tmp_path / "support.zip"
        result = write_support_archive(dest, report)
        assert result == dest
        assert dest.exists()
        assert zipfile.is_zipfile(dest)

    def test_write_zip_contains_diagnostics_json(self, tmp_path):
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS)
        dest = tmp_path / "support.zip"
        write_support_archive(dest, report)
        with zipfile.ZipFile(dest) as zf:
            assert "diagnostics.json" in zf.namelist()

    def test_write_json_valid_utf8(self, tmp_path):
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS)
        dest = tmp_path / "support.zip"
        write_support_archive(dest, report)
        data = _read_zip_json(dest)
        assert data["schema_version"] == 1

    def test_write_round_trip_all_fields(self, tmp_path):
        report = build_support_report(
            setup=VALID_SETUP, versions=VALID_VERSIONS, run=VALID_RUN
        )
        dest = tmp_path / "support.zip"
        write_support_archive(dest, report)
        data = _read_zip_json(dest)
        assert data["schema_version"] == 1
        assert data["setup"]["status"] == "ready"
        assert data["versions"]["adb"] == "1.0.41"
        assert data["run"]["status"] == "succeeded"
        assert data["run"]["targets"][0]["device_label"] == "Device 1"

    def test_write_creates_parent_dirs(self, tmp_path):
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS)
        dest = tmp_path / "a" / "b" / "support.zip"
        write_support_archive(dest, report)
        assert dest.exists()

    def test_write_atomic_replace(self, tmp_path):
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS)
        dest = tmp_path / "support.zip"
        # Write twice — second should replace atomically.
        write_support_archive(dest, report)
        write_support_archive(dest, report)
        assert dest.exists()


# ---------------------------------------------------------------------------
# Secret / extra-key exclusion
# ---------------------------------------------------------------------------


class TestSecretExclusion:
    def test_round_trip_exports_only_step_outcomes_and_excluded_count(self, tmp_path):
        run = {
            "status": "failed",
            "execution_plan": {
                "route": "usb",
                "adb_server_instance": "PRIVATE_INSTANCE",
                "excluded": [{"device_id": "PRIVATE_SERIAL", "reason": "PRIVATE_EXCLUSION"}],
            },
            "targets": [{
                "device_id": "PRIVATE_TARGET", "status": "failed",
                "result": {
                    "steps": [
                        {"id": "transport", "status": "succeeded", "transport_id": "PRIVATE_TRANSPORT"},
                        {"id": "network", "status": "skipped", "summary": "PRIVATE_NETWORK"},
                        {"id": "frame", "status": "failed", "code": "INVALID_FRAME", "path": "PRIVATE_PATH"},
                    ],
                },
            }],
        }
        report = build_support_report(setup=VALID_SETUP, versions={"desktop": "1.0.15"}, run=run)
        assert report["versions"]["desktop"] == "1.0.15"
        assert report["run"]["scope"] == {"route": "usb", "excluded_count": 1}
        assert report["run"]["targets"][0]["result"]["steps"] == [
            {"id": "transport", "status": "succeeded"},
            {"id": "network", "status": "skipped"},
            {"id": "frame", "status": "failed", "code": "INVALID_FRAME"},
        ]
        assert "PRIVATE_" not in json.dumps(report)

        report["run"]["scope"]["raw_reason"] = "PRIVATE_REASON"
        report["run"]["targets"][0]["result"]["steps"][0]["raw_output"] = "PRIVATE_OUTPUT"
        path = write_support_archive(tmp_path / "report.zip", report)
        archive = _read_zip_json(path)
        assert "PRIVATE_" not in json.dumps(archive)
        assert archive["run"]["scope"] == {"route": "usb", "excluded_count": 1}

        report["run"]["targets"][0]["result"]["steps"][0]["id"] = "PRIVATE_ID"
        with pytest.raises(ValueError, match="result.steps.id"):
            write_support_archive(path, report)
        assert _read_zip_json(path) == archive

    def test_extra_top_level_setup_keys_excluded(self):
        setup = {**VALID_SETUP, "token": "SECRET_TOKEN_123", "serial": "DEADBEEF"}
        report = build_support_report(setup=setup, versions=VALID_VERSIONS)
        raw = json.dumps(report)
        assert "SECRET_TOKEN_123" not in raw
        assert "token" not in raw
        assert "DEADBEEF" not in raw
        assert "serial" not in raw

    def test_extra_nested_result_keys_excluded(self):
        run = {
            "status": "succeeded",
            "targets": [
                {
                    "device_id": "ABC",
                    "status": "succeeded",
                    "result": {
                        "battery": 50,
                        "code": None,
                        "step": "check_threshold",
                        "last_ok_step": "check_threshold",
                        "safe_retry": False,
                        "log": "sensitive raw log data",
                        "screenshot_path": "/home/user/screen.png",
                        "input_text": "my password",
                    },
                }
            ],
        }
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS, run=run)
        raw = json.dumps(report)
        assert "sensitive raw log data" not in raw
        assert "log" not in raw
        assert "/home/user/screen.png" not in raw
        assert "screenshot_path" not in raw
        assert "my password" not in raw
        assert "input_text" not in raw

    def test_device_id_serial_not_in_output(self):
        run = {
            "status": "succeeded",
            "targets": [
                {"device_id": "MY_SERIAL_S123", "status": "succeeded", "result": None}
            ],
        }
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS, run=run)
        raw = json.dumps(report)
        assert "MY_SERIAL_S123" not in raw

    def test_extra_run_level_keys_excluded(self):
        run = {
            "status": "succeeded",
            "targets": [],
            "run_id": "RUN-XYZ-SECRET",
            "environment": {"HOME": "/root", "PATH": "/usr/bin"},
            "metadata": {"user": "alice"},
            "transport_ids": {"PRIVATE_SERIAL": "71"},
        }
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS, run=run)
        raw = json.dumps(report)
        assert "RUN-XYZ-SECRET" not in raw
        assert "run_id" not in raw
        assert "environment" not in raw
        assert "alice" not in raw
        assert "transport_ids" not in raw
        assert "PRIVATE_SERIAL" not in raw

    def test_target_extra_keys_excluded(self):
        run = {
            "status": "succeeded",
            "targets": [
                {
                    "device_id": "DEV1",
                    "status": "succeeded",
                    "result": None,
                    "url": "https://example.com/secret",
                    "request_id": "req-999",
                }
            ],
        }
        report = build_support_report(setup=VALID_SETUP, versions=VALID_VERSIONS, run=run)
        raw = json.dumps(report)
        assert "https://example.com/secret" not in raw
        assert "request_id" not in raw


# ---------------------------------------------------------------------------
# Version validation
# ---------------------------------------------------------------------------


class TestVersionValidation:
    @pytest.mark.parametrize(
        "good",
        ["1.0.41", "2.3", "31.1.3", "1.0"],
    )
    def test_valid_versions_accepted(self, good):
        report = build_support_report(
            setup=VALID_SETUP, versions={"adb": good}
        )
        assert report["versions"]["adb"] == good

    @pytest.mark.parametrize(
        "bad",
        [
            "1.0.41-dev",          # has suffix
            "v1.0.41",             # has prefix letter
            "1.0.41 (stable)",     # has description
            "latest",              # arbitrary string
            "",                    # empty
            "10.0.0.1",
            "1.2.3.4.5",           # too many components
            "1." * 11,             # way too long
            "adb version 1.0.41",  # full sentence
            "1000.0",              # component out of range
        ],
    )
    def test_invalid_versions_rejected(self, bad):
        with pytest.raises(ValueError):
            build_support_report(setup=VALID_SETUP, versions={"adb": bad})

    def test_non_string_version_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(setup=VALID_SETUP, versions={"adb": 141})

    def test_unknown_tool_name_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(
                setup=VALID_SETUP,
                versions={"adb": "1.0.41", "nmap": "7.94"},
            )

    def test_empty_versions_accepted(self):
        report = build_support_report(setup=VALID_SETUP, versions={})
        assert report["versions"] == {}


# ---------------------------------------------------------------------------
# Setup validation
# ---------------------------------------------------------------------------


class TestSetupValidation:
    def test_invalid_status_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(
                setup={**VALID_SETUP, "status": "partially_ok"},
                versions=VALID_VERSIONS,
            )

    def test_negative_count_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(
                setup={**VALID_SETUP, "ready_count": -1},
                versions=VALID_VERSIONS,
            )

    def test_float_count_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(
                setup={**VALID_SETUP, "ready_count": 1.5},
                versions=VALID_VERSIONS,
            )

    def test_missing_counts_default_to_zero(self):
        report = build_support_report(
            setup={"status": "ready"}, versions=VALID_VERSIONS
        )
        assert report["setup"]["ready_count"] == 0
        assert report["setup"]["other_count"] == 0

    def test_all_valid_statuses_accepted(self):
        for status in ("ready", "ready_with_issues", "adb_error", "checking"):
            report = build_support_report(
                setup={**VALID_SETUP, "status": status},
                versions=VALID_VERSIONS,
            )
            assert report["setup"]["status"] == status

    def test_bool_as_int_count_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(
                setup={**VALID_SETUP, "ready_count": True},
                versions=VALID_VERSIONS,
            )


# ---------------------------------------------------------------------------
# Run / result validation
# ---------------------------------------------------------------------------


class TestRunValidation:
    def test_invalid_run_status_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(
                setup=VALID_SETUP,
                versions=VALID_VERSIONS,
                run={"status": "in_progress", "targets": []},
            )

    def test_invalid_device_status_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(
                setup=VALID_SETUP,
                versions=VALID_VERSIONS,
                run={
                    "status": "succeeded",
                    "targets": [
                        {"device_id": "D1", "status": "FINISHED", "result": None}
                    ],
                },
            )

    def test_invalid_error_code_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(
                setup=VALID_SETUP,
                versions=VALID_VERSIONS,
                run={
                    "status": "succeeded",
                    "targets": [
                        {
                            "device_id": "D1",
                            "status": "failed",
                            "result": {
                                "battery": 50,
                                "code": "CUSTOM_ERROR",
                                "step": "android_version",
                                "last_ok_step": "transport",
                                "safe_retry": False,
                            },
                        }
                    ],
                },
            )

    def test_allowed_error_codes_pass(self):
        for code in (
            "USB_DISCONNECTED",
            "USB_SESSION_CHANGED",
            "APP_NOT_INSTALLED",
            "ADB_UNAUTHORIZED",
            "TIMEOUT",
            "PROBE_FAILED",
            "BATTERY_LOW",
            "RUN_INTERRUPTED",
        ):
            report = build_support_report(
                setup=VALID_SETUP,
                versions=VALID_VERSIONS,
                run={
                    "status": "failed",
                    "targets": [
                        {
                            "device_id": "D1",
                            "status": "failed",
                            "result": {
                                "battery": 50,
                                "code": code,
                                "step": "installed_app" if code == "APP_NOT_INSTALLED" else "transport",
                                "last_ok_step": "transport",
                                "safe_retry": False,
                            },
                        }
                    ],
                },
            )
            assert report["run"]["targets"][0]["result"]["code"] == code

    def test_invalid_step_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(
                setup=VALID_SETUP,
                versions=VALID_VERSIONS,
                run={
                    "status": "succeeded",
                    "targets": [
                        {
                            "device_id": "D1",
                            "status": "succeeded",
                            "result": {
                                "battery": 50,
                                "code": None,
                                "step": "HACKING",
                                "last_ok_step": "transport",
                                "safe_retry": False,
                            },
                        }
                    ],
                },
            )

    def test_battery_above_100_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(
                setup=VALID_SETUP,
                versions=VALID_VERSIONS,
                run={
                    "status": "succeeded",
                    "targets": [
                        {
                            "device_id": "D1",
                            "status": "succeeded",
                            "result": {
                                "battery": 101,
                                "code": None,
                                "step": "check_threshold",
                                "last_ok_step": "check_threshold",
                                "safe_retry": False,
                            },
                        }
                    ],
                },
            )

    def test_safe_retry_non_bool_rejected(self):
        with pytest.raises(ValueError):
            build_support_report(
                setup=VALID_SETUP,
                versions=VALID_VERSIONS,
                run={
                    "status": "succeeded",
                    "targets": [
                        {
                            "device_id": "D1",
                            "status": "succeeded",
                            "result": {
                                "battery": 50,
                                "code": None,
                                "step": "check_threshold",
                                "last_ok_step": "check_threshold",
                                "safe_retry": "yes",
                            },
                        }
                    ],
                },
            )

    def test_null_result_ok(self):
        report = build_support_report(
            setup=VALID_SETUP,
            versions=VALID_VERSIONS,
            run={
                "status": "queued",
                "targets": [{"device_id": "D1", "status": "queued", "result": None}],
            },
        )
        assert report["run"]["targets"][0]["result"] is None


# ---------------------------------------------------------------------------
# Writer safety — direct unsafe input
# ---------------------------------------------------------------------------


class TestWriterSafety:
    def test_writer_rejects_extra_keys_in_setup(self, tmp_path):
        """Caller cannot smuggle extra keys by passing a crafted report dict."""
        malicious_report = {
            "schema_version": 1,
            "setup": {
                **VALID_SETUP,
                "secret_token": "SUPER_SECRET",
            },
            "versions": VALID_VERSIONS,
            "run": None,
        }
        dest = tmp_path / "out.zip"
        # Writer silently excludes extra setup keys (they are ignored, not in output).
        write_support_archive(dest, malicious_report)
        data = _read_zip_json(dest)
        assert "secret_token" not in data["setup"]
        assert "SUPER_SECRET" not in json.dumps(data)

    def test_writer_rejects_wrong_schema_version(self, tmp_path):
        malicious_report = {
            "schema_version": 99,
            "setup": VALID_SETUP,
            "versions": VALID_VERSIONS,
            "run": None,
        }
        with pytest.raises(ValueError, match="schema_version"):
            write_support_archive(tmp_path / "out.zip", malicious_report)

    def test_writer_rejects_bad_version_string(self, tmp_path):
        crafted_report = {
            "schema_version": 1,
            "setup": VALID_SETUP,
            "versions": {"adb": "1.0.41; rm -rf /"},
            "run": None,
        }
        with pytest.raises(ValueError):
            write_support_archive(tmp_path / "out.zip", crafted_report)

    def test_writer_rejects_unknown_tool(self, tmp_path):
        crafted_report = {
            "schema_version": 1,
            "setup": VALID_SETUP,
            "versions": {"adb": "1.0.41", "evil_tool": "0.1"},
            "run": None,
        }
        with pytest.raises(ValueError):
            write_support_archive(tmp_path / "out.zip", crafted_report)

    def test_writer_rejects_bad_device_label(self, tmp_path):
        crafted_report = {
            "schema_version": 1,
            "setup": VALID_SETUP,
            "versions": VALID_VERSIONS,
            "run": {
                "status": "succeeded",
                "targets": [
                    {
                        "device_label": "serial-DEADBEEF",  # not "Device N"
                        "status": "succeeded",
                        "result": None,
                    }
                ],
            },
        }
        with pytest.raises(ValueError):
            write_support_archive(tmp_path / "out.zip", crafted_report)

        crafted_report["run"]["targets"][0]["device_label"] = "Device PRIVATE_SERIAL"
        with pytest.raises(ValueError):
            write_support_archive(tmp_path / "out.zip", crafted_report)

    def test_writer_rejects_non_mapping(self, tmp_path):
        with pytest.raises((ValueError, AttributeError, TypeError)):
            write_support_archive(tmp_path / "out.zip", "not a mapping")  # type: ignore[arg-type]

    def test_writer_excludes_nested_secrets_in_result(self, tmp_path):
        """Extra result keys from a crafted mapping are excluded."""
        report_dict = build_support_report(
            setup=VALID_SETUP, versions=VALID_VERSIONS, run=VALID_RUN
        )
        # Inject a secret into an already-labelled result dict before writing.
        import copy

        crafted = copy.deepcopy(report_dict)
        crafted["run"]["targets"][0]["result"]["secret_key"] = "HIDDEN_VALUE"
        dest = tmp_path / "out.zip"
        write_support_archive(dest, crafted)
        data = _read_zip_json(dest)
        raw = json.dumps(data)
        assert "HIDDEN_VALUE" not in raw
        assert "secret_key" not in raw


# ---------------------------------------------------------------------------
# Failure cleanup
# ---------------------------------------------------------------------------


class TestFailureCleanup:
    def test_no_temp_file_left_after_bad_schema_version(self, tmp_path):
        bad_report = {
            "schema_version": 999,
            "setup": VALID_SETUP,
            "versions": VALID_VERSIONS,
            "run": None,
        }
        dest = tmp_path / "fail.zip"
        with pytest.raises(ValueError):
            write_support_archive(dest, bad_report)
        # Destination must not be created.
        assert not dest.exists()
        # No leftover temp files.
        leftovers = list(tmp_path.glob("*.tmp"))
        assert leftovers == []

    def test_no_temp_file_left_after_bad_version_string(self, tmp_path):
        bad_report = {
            "schema_version": 1,
            "setup": VALID_SETUP,
            "versions": {"adb": "NOT_A_VERSION"},
            "run": None,
        }
        dest = tmp_path / "fail.zip"
        with pytest.raises(ValueError):
            write_support_archive(dest, bad_report)
        assert not dest.exists()
        leftovers = list(tmp_path.glob("*.tmp"))
        assert leftovers == []

