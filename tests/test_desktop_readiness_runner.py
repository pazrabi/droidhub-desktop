import subprocess
import sys
from functools import partial
from threading import Event

import pytest

from desktop.readiness_runner import ReadinessRunner
from desktop.readiness_runtime import claim_journal_writer
from desktop.run_store import RunStore


def test_runner_cancels_active_targets_and_does_not_replay_persisted_request(tmp_path):
    started = Event()
    second_started = Event()

    def probe(serial, *, min_battery, cancelled):
        (started if serial == "A" else second_started).set()
        assert min_battery == 17
        for _ in range(500):
            if cancelled():
                return {"status": "cancelled", "safe_retry": True}
            Event().wait(0.005)
        raise AssertionError("Expected cancellation")

    path = str(tmp_path / "journal.sqlite3")
    with RunStore(path) as store:
        runner = ReadinessRunner(store, probe)
        run_id = runner.start(["A", "B"], min_battery=17, request_id="request")
        assert started.wait(2) and second_started.wait(2)
        assert runner.start(["A", "B"], min_battery=17, request_id="request") == run_id
        assert runner.snapshot(run_id)["scenario_version"] == "1.0.0"
        with pytest.raises(ValueError, match="different snapshot"):
            runner.start(["A", "B"], min_battery=18, request_id="request")
        with pytest.raises(RuntimeError):
            runner.start(["C"], request_id="other")
        assert runner.cancel(run_id)
        runner.close()
        assert runner.snapshot(run_id)["status"] == "cancelled"
        with pytest.raises(RuntimeError):
            runner.start(["C"], request_id="other")

    with RunStore(path) as store:
        started.clear()
        second_started.clear()
        runner = ReadinessRunner(store, probe)
        assert runner.start(["A", "B"], min_battery=17, request_id="request") == run_id
        with pytest.raises(ValueError):
            runner.start(["B", "A"], min_battery=17, request_id="request")
        runner.close()
        assert not started.is_set() and not second_started.is_set()


def test_active_run_owns_journal_writer_across_processes(tmp_path):
    entered = Event()
    release = Event()
    path = tmp_path / "journal.sqlite3"

    def probe(*args, **kwargs):
        entered.set()
        release.wait(8)
        return {"status": "succeeded"}

    code = """
import sys
from desktop.readiness_runtime import claim_journal_writer
try:
    with claim_journal_writer(sys.argv[1]):
        pass
except RuntimeError:
    sys.exit(7)
"""
    with RunStore(str(path)) as store:
        runner = ReadinessRunner(store, probe, acquire_writer=partial(claim_journal_writer, path))
        run_id = runner.start(["A"], request_id="owner")
        try:
            assert entered.wait(2)
            attempt = subprocess.run([sys.executable, "-c", code, str(path)], timeout=5)
            assert attempt.returncode == 7
        finally:
            release.set()
            runner.close()
        assert runner.snapshot(run_id)["status"] == "succeeded"
        assert subprocess.run([sys.executable, "-c", code, str(path)], timeout=5).returncode == 0


def test_new_writer_finalizes_interrupted_targets_without_replaying_them(tmp_path):
    path = tmp_path / "journal.sqlite3"
    with RunStore(str(path)) as store:
        run_id = store.create_run(
            scenario="readiness", request_id="interrupted", targets=["a", "b"], params={"min_battery": 20},
        )
        store.record_target(run_id, "a", {"status": "succeeded", "battery": 90})

    with RunStore(str(path)) as store:
        invoked = []
        runner = ReadinessRunner(
            store, lambda serial, **_: invoked.append(serial),
            acquire_writer=partial(claim_journal_writer, path, store=store),
        )
        try:
            assert runner.start(["a", "b"], request_id="interrupted") == run_id
            assert not invoked
            report = runner.snapshot(run_id)
            assert report["status"] == "partial"
            assert report["targets"][0]["result"] == {"status": "succeeded", "battery": 90}
            assert report["targets"][1]["result"] == {
                "status": "failed", "code": "RUN_INTERRUPTED", "safe_retry": True,
            }
        finally:
            runner.close()
