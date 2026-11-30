"""USB-диагностика через CLI, точный ADB-транспорт и SQLite."""

from functools import partial
from io import BytesIO
import json
import struct
import subprocess
from threading import Event
from zlib import crc32

from PIL import Image
import pytest

from desktop.binaries import BinaryInfo
from desktop.readiness_runner import ReadinessRunner
from desktop.readiness_runtime import claim_journal_writer
from desktop.readiness_scenario import USB_DIAGNOSTICS, run_usb_diagnostics
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.run_cli import main
from desktop.run_history import get_run
from desktop.run_store import RunStore


def png_frame() -> bytes:
    output = BytesIO()
    Image.new("RGB", (32, 48), "red").save(output, format="PNG")
    return output.getvalue()


def bad_png() -> bytes:
    # Валидные заголовок и CRC chunks, но непригодный для декодирования IDAT.
    png = png_frame()
    chunk = b"IDATnot-zlib"
    return png[:33] + struct.pack(">I", len(chunk) - 4) + chunk + struct.pack(">I", crc32(chunk)) + png[-12:]


class FakeAdb:
    def __init__(self):
        self.calls = []
        self.android = "14.0.1\n"
        self.frames = {"7": png_frame(), "9": png_frame()}

    def __call__(self, command, *, timeout, text=False, **kwargs):
        self.calls.append(command)
        assert timeout > 0
        args = command[1:]
        if args == ["devices", "-l"]:
            assert text
            output = (
                "List of devices attached\n"
                "PHONE_A device usb:1-1 transport_id:7\n"
                "PHONE_B device usb:1-2 transport_id:9\n"
                "OTHER device usb:1-3 transport_id:11\n"
            )
            return subprocess.CompletedProcess(command, 0, output, "")
        assert args[0] == "-t"
        transport, *operation = args[1:]
        assert transport in {"7", "9"}
        if operation == ["shell", "getprop", "ro.build.version.release"]:
            assert text
            return subprocess.CompletedProcess(command, 0, self.android, "")
        if operation == ["shell", "dumpsys", "battery"]:
            assert text
            return subprocess.CompletedProcess(command, 0, "level: 4\nRAW_BATTERY_OUTPUT", "")
        assert operation == ["exec-out", "screencap", "-p"] and not text
        frame = self.frames[transport]
        if isinstance(frame, Exception):
            raise frame
        if frame is None:
            return subprocess.CompletedProcess(command, 1, b"", b"error: device offline RAW_ADB_ERROR")
        return subprocess.CompletedProcess(command, 0, frame, b"")


@pytest.fixture
def adb(monkeypatch):
    fake = FakeAdb()
    monkeypatch.setattr("desktop.readiness_runtime.find_adb", lambda: BinaryInfo("adb", True, "fake-adb"))
    monkeypatch.setattr(
        "desktop.readiness_runtime.USBReadinessProbe",
        partial(USBReadinessProbe, runner=fake),
    )
    from desktop.readiness_runtime import run_usb_scenario

    def start_inline(path, serials, **options):
        return run_usb_scenario(path, serials, **options)["run_id"]

    monkeypatch.setattr("desktop.scenario_worker.start_run", start_inline)
    return fake


def cli_json(capsys, *argv) -> dict:
    assert main(["--json", *argv]) == 0
    return json.loads(capsys.readouterr().out)


def test_cli_diagnostics_two_targets_and_reopened_report(adb, tmp_path, capsys):
    path = tmp_path / "runs.sqlite3"
    targets = ["--device", "PHONE_A", "--device", "PHONE_B"]
    options = ["--scenario", USB_DIAGNOSTICS, "--check-frame", *targets]
    plan = cli_json(capsys, "--database", str(path), "plan", *options)
    assert plan == {
        "schema_version": 1, "scenario": USB_DIAGNOSTICS, "scenario_version": "1.0.0",
        "params": {"check_frame": True}, "targets": ["PHONE_A", "PHONE_B"],
    }
    assert not path.exists() and not adb.calls
    adb.frames["9"] = None

    check = ["--database", str(path), "check", *options, "--request-id", "test-request",
             "--confirm", "PHONE_B", "PHONE_A"]
    report = cli_json(capsys, *check)
    assert report["scenario_version"] == plan["scenario_version"]
    assert report["scenario"] == USB_DIAGNOSTICS
    assert report["params"] == plan["params"]
    assert report["status"] == "partial"
    a, b = report["targets"]
    assert (a["device_id"], a["status"], a["result"]["last_ok_step"]) == ("PHONE_A", "succeeded", "frame")
    assert a["result"]["battery"] == 4
    assert a["result"]["steps"][-1] == {"id": "frame", "status": "succeeded", "width": 32, "height": 48}
    assert (b["device_id"], b["status"], b["result"]["last_ok_step"]) == ("PHONE_B", "failed", "battery")
    assert (b["result"]["step"], b["result"]["code"]) == ("frame", "USB_DISCONNECTED")
    assert sorted(cmd[2] for cmd in adb.calls if "screencap" in cmd) == ["7", "9"]
    calls_before_retry = list(adb.calls)
    assert cli_json(capsys, *check) == report
    assert adb.calls == calls_before_retry

    assert cli_json(capsys, "--database", str(path), "status", report["run_id"]) == report
    first_page = cli_json(capsys, "--database", str(path), "events", report["run_id"], "--limit", "2")
    next_page = cli_json(
        capsys, "--database", str(path), "events", report["run_id"], "--after", str(first_page["next_cursor"]),
    )
    events = first_page["events"] + next_page["events"]
    for serial, status in (("PHONE_A", "succeeded"), ("PHONE_B", "failed")):
        target_events = [event for event in events if event["device_id"] == serial]
        assert [event["step_id"] for event in target_events] == ["transport", "android_version", "battery", "frame", None]
        assert target_events[-2]["status"] == target_events[-1]["status"] == status
    assert next_page["status"] == "partial"
    history = cli_json(capsys, "--database", str(path), "history")
    assert history["runs"][0]["scenario"] == USB_DIAGNOSTICS
    with RunStore(str(path)) as reopened:
        assert reopened.get_run(report["run_id"]) == report
    assert b"RAW_" not in path.read_bytes()
    assert b"\x89PNG" not in path.read_bytes()

    assert main(["--database", str(path), "status", report["run_id"]]) == 0
    text = capsys.readouterr().out
    assert "partial" in text and USB_DIAGNOSTICS in text
    assert "PHONE_B  failed  USB_DISCONNECTED" in text and "last_ok_step=battery" in text


def test_usb_diagnostics_rejects_transport_changed_mid_run():
    fake = FakeAdb()

    def replace_transport_after_android_version(command, **kwargs):
        if (command[1:] == ["devices", "-l"]
                and any("ro.build.version.release" in call for call in fake.calls)):
            fake.calls.append(command)
            return subprocess.CompletedProcess(
                command, 0, "List of devices attached\nPHONE_A device usb:1-1 transport_id:12\n", "",
            )
        return fake(command, **kwargs)

    probe = USBReadinessProbe("fake-adb", runner=replace_transport_after_android_version)
    report = run_usb_diagnostics(probe, "PHONE_A", check_frame=True)
    assert report["status"] == "failed"
    assert report["code"] == "USB_SESSION_CHANGED"
    assert report["safe_retry"] is False
    assert report["last_ok_step"] == "android_version"
    assert not any(cmd[1:3] == ["-t", "12"] for cmd in fake.calls)


def test_registered_package_check_requires_exact_package_name(adb, monkeypatch, tmp_path, capsys):
    def shell(command, **options):
        if command[3:6] == ["shell", "pm", "list"]:
            adb.calls.append(command)
            return subprocess.CompletedProcess(command, 0, "package:com.example.app.extra\n", "")
        return adb(command, **options)

    monkeypatch.setattr("desktop.readiness_runtime.USBReadinessProbe", partial(USBReadinessProbe, runner=shell))
    db = ["--database", str(tmp_path / "runs.sqlite3")]
    scope = ["--device", "PHONE_A", "--confirm", "PHONE_A"]
    options = ["--scenario", "package_check", "--package", "com.example.app"]
    report = cli_json(capsys, *db, "check", *scope, *options)
    assert report["params"] == {"package": "com.example.app"}
    assert report["targets"][0]["result"]["code"] == "APP_NOT_INSTALLED"
    assert adb.calls[-1] == ["fake-adb", "-t", "7", "shell", "pm", "list", "packages", "--user", "0", "com.example.app"]
    before = list(adb.calls)
    assert main([*db, "check", *scope, "--scenario", "package_check", "--package", "not a package"]) == 1
    assert adb.calls == before


def test_cli_default_readiness_still_applies_battery_threshold(adb, tmp_path, capsys):
    db = ["--database", str(tmp_path / "runs.sqlite3")]
    target = ["--device", "PHONE_A", "--confirm", "PHONE_A"]
    readiness = cli_json(capsys, *db, "check", *target, "--min-battery", "5")
    assert readiness["scenario"] == "readiness"
    assert readiness["params"] == {"min_battery": 5}
    assert readiness["targets"][0]["result"]["code"] == "BATTERY_LOW"
    diagnostics = cli_json(capsys, *db, "check", *target, "--scenario", USB_DIAGNOSTICS)
    assert diagnostics["status"] == "succeeded"
    assert diagnostics["targets"][0]["result"]["last_ok_step"] == "battery"
    assert all("screencap" not in cmd for cmd in adb.calls)


@pytest.mark.parametrize(
    ("frame", "code"),
    [(subprocess.TimeoutExpired("adb", 1), "TIMEOUT"), (bad_png(), "INVALID_FRAME")],
)
def test_probe_frame_failure(frame, code):
    fake = FakeAdb()
    fake.frames["7"] = frame
    report = run_usb_diagnostics(USBReadinessProbe("adb", fake), "PHONE_A", check_frame=True)
    assert report["status"] == "failed"
    assert report["code"] == code
    assert report["step"] == "frame"
    assert report["last_ok_step"] == "battery"
    assert report["steps"][-1] == {"id": "frame", "status": "failed"}


def test_diagnostics_rejects_unparsed_android_output():
    fake = FakeAdb()
    fake.android = "14\nRAW_ANDROID_OUTPUT\n"
    report = run_usb_diagnostics(USBReadinessProbe("adb", fake), "PHONE_A")
    assert report["code"] == "PROBE_FAILED"
    assert report["last_ok_step"] == "transport"
    assert "RAW_ANDROID_OUTPUT" not in json.dumps(report)


def test_cancellation_during_diagnostic_frame_persists_terminal_report(tmp_path):
    entered = Event()
    release = Event()
    fake = FakeAdb()

    def blocked_frame(command, **kwargs):
        if "screencap" in command:
            entered.set()
            if not release.wait(4):
                raise AssertionError("Тест не освободил заблокированную команду")
        return fake(command, **kwargs)

    path = tmp_path / "runs.sqlite3"
    probe = USBReadinessProbe("adb", blocked_frame)
    with RunStore(str(path)) as store:
        runner = ReadinessRunner(store, None, check_usb_diagnostics=partial(run_usb_diagnostics, probe))
        try:
            run_id = runner.start(
                ["PHONE_A"], scenario=USB_DIAGNOSTICS, check_frame=True, request_id="cancel-diagnostics",
            )
            assert entered.wait(2)
            assert runner.cancel(run_id)
        finally:
            release.set()
            runner.close()
        assert not runner.is_active(run_id)

    report = get_run(path, run_id)
    assert report["status"] == "cancelled"
    result = report["targets"][0]["result"]
    assert (result["status"], result["step"], result["last_ok_step"], result["code"]) == (
        "cancelled", "frame", "battery", None,
    )


def test_new_writer_finalizes_interrupted_diagnostics(tmp_path):
    path = tmp_path / "runs.sqlite3"
    with RunStore(str(path)) as store:
        run_id = store.create_run(
            scenario=USB_DIAGNOSTICS, request_id="interrupted", targets=["PHONE_A", "PHONE_B"],
            params={"check_frame": True},
        )
        store.record_target(run_id, "PHONE_A", {"status": "succeeded", "last_ok_step": "frame"})
        assert store.get_run(run_id)["status"] == "running"

    with RunStore(str(path)) as store, claim_journal_writer(path, store=store):
        report = store.get_run(run_id)
        assert report["status"] == "partial"
        assert report["targets"][0]["result"]["last_ok_step"] == "frame"
        assert report["targets"][1]["result"]["code"] == "RUN_INTERRUPTED"
    assert get_run(path, run_id) == report
