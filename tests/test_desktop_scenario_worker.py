"""Exercise the real out-of-process CLI and a temporary, read-only ADB fixture."""

from concurrent.futures import ThreadPoolExecutor
import json
import os
import signal
import subprocess
import sys
from time import monotonic, sleep

import pytest


@pytest.fixture
def launcher(tmp_path, monkeypatch):
    if os.name == "nt":
        pytest.skip("The fake adb entry point requires a POSIX shebang.")
    adb = tmp_path / "adb"
    adb.write_text(
        f"#!{sys.executable}\n"
        """from pathlib import Path
import os
import sys
from time import monotonic, sleep

root = Path(__file__).parent
args = sys.argv[1:]
session_file = root / "transport"
session = session_file.read_text() if session_file.exists() else "7"
if args == ["version"]:
    print("Android Debug Bridge version 1.0.41")
elif args == ["devices", "-l"]:
    print("List of devices attached")
    print(f"PHONE_A device usb:1-1 transport_id:{session}")
elif args == ["-t", session, "shell", "getprop", "ro.build.version.release"]:
    with (root / "getprop.log").open("a") as log:
        log.write("getprop\\n")
    (root / "worker.pid").write_text(str(os.getppid()))
    deadline = monotonic() + 4
    while not (root / "release").exists() and monotonic() < deadline:
        sleep(0.01)
    print("14")
elif args == ["-t", session, "shell", "dumpsys", "battery"]:
    (root / "battery.log").touch()
    print("level: 75")
else:
    sys.exit(1)
""",
        encoding="utf-8",
    )
    adb.chmod(0o700)
    monkeypatch.setenv("DROIDHUB_ADB_PATH", str(adb))
    monkeypatch.setenv("ADB_SERVER_SOCKET", "tcp:192.0.2.42:55037")
    database = tmp_path / "runs.sqlite3"

    def cli(*args, expected=0):
        proc = subprocess.run(
            [sys.executable, "-m", "desktop.run_cli", "--database", str(database), "--json", *args],
            capture_output=True, text=True, timeout=30,
        )
        assert proc.returncode == expected, proc.stderr
        return json.loads(proc.stdout) if expected == 0 else proc.stderr

    yield cli
    (tmp_path / "release").touch()


_SCOPE = ("--device", "PHONE_A", "--confirm", "PHONE_A")


def _wait_for_live_step(cli, run_id, tmp_path):
    deadline = monotonic() + 4
    while monotonic() < deadline:
        report = cli("status", run_id)
        if (tmp_path / "worker.pid").is_file() and report["status"] == "running":
            assert report["targets"][0]["progress"]["id"] == "transport"
            return
        sleep(0.02)
    pytest.fail("The detached worker did not reach its held ADB step.")


def _wait_for_terminal(cli, run_id):
    deadline = monotonic() + 6
    while monotonic() < deadline:
        report = cli("status", run_id)
        if report["status"] not in {"queued", "running"}:
            return report
        sleep(0.02)
    pytest.fail("The detached worker left its journal active.")


def test_detached_start_reuses_request_and_accepts_cancel_from_another_cli(launcher, tmp_path):
    def start():
        return launcher("start", *_SCOPE, "--request-id", "same-request")["run_id"]

    with ThreadPoolExecutor(max_workers=2) as callers:
        first, second = callers.submit(start), callers.submit(start)
        run_id = first.result()
        assert second.result() == run_id

    _wait_for_live_step(launcher, run_id, tmp_path)
    busy = launcher("start", *_SCOPE, "--request-id", "new-request", expected=3)
    assert "уже выполняется" in busy
    assert launcher("cancel", run_id)["cancel_requested"]
    (tmp_path / "release").touch()
    report = _wait_for_terminal(launcher, run_id)
    assert report["status"] == "cancelled"
    assert report["targets"][0]["result"]["step"] == "battery"
    assert (tmp_path / "getprop.log").read_text().splitlines() == ["getprop"]
    assert not launcher("cancel", run_id)["cancel_requested"]
    adb = tmp_path / "adb"
    adb.rename(tmp_path / "old-adb")
    assert start() == run_id
    assert [event["status"] for event in launcher("events", run_id)["events"]] == [
        "succeeded", "succeeded", "cancelled",
    ]


def test_status_recovers_a_dead_executor_without_replaying_the_run(launcher, tmp_path):
    run_id = launcher("start", *_SCOPE, "--request-id", "crash-case")["run_id"]
    _wait_for_live_step(launcher, run_id, tmp_path)
    os.kill(int((tmp_path / "worker.pid").read_text()), signal.SIGKILL)
    (tmp_path / "release").touch()
    report = _wait_for_terminal(launcher, run_id)
    assert report["status"] == "failed"
    assert report["targets"][0]["result"]["code"] == "RUN_INTERRUPTED"
    assert launcher("start", *_SCOPE, "--request-id", "crash-case")["run_id"] == run_id
    assert (tmp_path / "getprop.log").read_text().splitlines() == ["getprop"]
    result = launcher("check", *_SCOPE, "--request-id", "new-after-crash")
    assert result["run_id"] != run_id
    assert result["status"] == "succeeded"


def test_confirmed_plan_refuses_replacement_before_any_device_command(launcher, tmp_path):
    plan = launcher("plan", "--device", "PHONE_A", "--snapshot-usb")
    assert plan["transport_ids"] == {"PHONE_A": "7"}
    (tmp_path / "transport").write_text("8")

    bound = (*_SCOPE, "--transport", "PHONE_A=7", "--request-id", "confirmed-plan")
    report = launcher("check", *bound)
    assert report["transport_ids"] == plan["transport_ids"]
    assert report["execution_plan"] == plan["execution_plan"] == {"route": "usb", "excluded": []}
    result = report["targets"][0]["result"]
    assert result["step"] == "transport"
    assert result["code"] == "USB_SESSION_CHANGED"
    assert not result["safe_retry"]
    assert not (tmp_path / "getprop.log").exists()

    assert launcher("start", *bound)["run_id"] == report["run_id"]
    assert "different snapshot" in launcher(
        "start", *_SCOPE, "--transport", "PHONE_A=8", "--request-id", "confirmed-plan", expected=3,
    )
    launcher("start", *_SCOPE, "--transport", "WRONG_PHONE=8", expected=1)
    assert not (tmp_path / "getprop.log").exists()
    (tmp_path / "release").touch()
    assert launcher("check", *_SCOPE, "--transport", "PHONE_A=8")["status"] == "succeeded"


def test_confirmed_session_change_between_steps_stops_the_remaining_commands(launcher, tmp_path):
    run_id = launcher("start", *_SCOPE, "--transport", "PHONE_A=7")["run_id"]
    _wait_for_live_step(launcher, run_id, tmp_path)
    (tmp_path / "transport").write_text("8")
    (tmp_path / "release").touch()

    result = _wait_for_terminal(launcher, run_id)["targets"][0]["result"]
    assert result["step"] == "battery"
    assert result["last_ok_step"] == "android_version"
    assert result["code"] == "USB_SESSION_CHANGED"
    assert not result["safe_retry"]
    assert not (tmp_path / "battery.log").exists()


def test_worker_persists_and_checks_adb_server_instance(launcher, tmp_path):
    instance = "a" * 64
    report = launcher("check", *_SCOPE, "--transport", "PHONE_A=7", "--adb-server-instance", instance)
    assert report["execution_plan"]["adb_server_instance"] == instance
    assert report["targets"][0]["result"]["code"] == "USB_SESSION_CHANGED"
    assert not (tmp_path / "getprop.log").exists()
