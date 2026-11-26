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
if args == ["version"]:
    print("Android Debug Bridge version 1.0.41")
elif args == ["devices", "-l"]:
    print("List of devices attached")
    print("PHONE_A device usb:1-1 transport_id:7")
elif args == ["-t", "7", "shell", "getprop", "ro.build.version.release"]:
    with (root / "getprop.log").open("a") as log:
        log.write("getprop\\n")
    (root / "worker.pid").write_text(str(os.getppid()))
    deadline = monotonic() + 4
    while not (root / "release").exists() and monotonic() < deadline:
        sleep(0.01)
    print("14")
elif args == ["-t", "7", "shell", "dumpsys", "battery"]:
    print("level: 75")
else:
    sys.exit(1)
""",
        encoding="utf-8",
    )
    adb.chmod(0o700)
    monkeypatch.setenv("DROIDHUB_ADB_PATH", str(adb))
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
