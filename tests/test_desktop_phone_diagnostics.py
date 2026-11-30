from __future__ import annotations

from io import BytesIO
import json
import subprocess
from unittest.mock import Mock, patch

from PIL import Image
import pytest

from desktop.phone_diagnostics import (
    BATTERY_UNHEALTHY,
    NO_DEFAULT_NETWORK,
    STATUS_SKIPPED,
    STEP_BOOT,
    STEP_HARDWARE,
    STEP_MEMORY,
    STEP_NETWORK,
    STEP_STORAGE,
    run_phone_diagnostics,
)
from desktop.readiness_scenario import (
    ADB_UNAUTHORIZED,
    BATTERY_LOW,
    INVALID_FRAME,
    PROBE_FAILED,
    STATUS_CANCELLED,
    STATUS_FAILED,
    STATUS_SUCCEEDED,
    STEP_ANDROID_VERSION,
    STEP_BATTERY,
    STEP_CHECK_THRESHOLD,
    STEP_FRAME,
    STEP_TRANSPORT,
    TIMEOUT,
    USB_DISCONNECTED,
    USB_SESSION_CHANGED,
    ProbeError,
)
from desktop.readiness_usb_probe import USBReadinessProbe

ALLOWED_RESULT_KEYS = frozenset({
    "device_id",
    "status",
    "step",
    "code",
    "last_ok_step",
    "safe_retry",
    "route",
    "steps",
    "battery",
})

EXPECTED_STEP_IDS = [
    STEP_TRANSPORT,
    STEP_ANDROID_VERSION,
    STEP_BOOT,
    STEP_BATTERY,
    STEP_STORAGE,
    STEP_MEMORY,
    STEP_NETWORK,
    STEP_FRAME,
    STEP_HARDWARE,
]


def _reply(output: str | bytes = "", error: str = "", code: int = 0) -> subprocess.CompletedProcess:
    return subprocess.CompletedProcess([], code, output, error)


def _inventory(rows: str = "PHONE device usb:1-2 transport_id:7") -> subprocess.CompletedProcess:
    return _reply(f"List of devices attached\n{rows}\n")


def _png_bytes(width: int = 64, height: int = 32) -> bytes:
    buf = BytesIO()
    Image.new("RGB", (width, height), color=(10, 20, 30)).save(buf, format="PNG")
    return buf.getvalue()


SAMPLE_BATTERY = (
    "Current Battery Service state:\n"
    "  AC powered: false\n"
    "  USB powered: true\n"
    "  status: 2\n"
    "  health: 2\n"
    "  level: 85\n"
    "  temperature: 295\n"
)

SAMPLE_DF = (
    "Filesystem      1K-blocks     Used Available Use% Mounted on\n"
    "/dev/block/dm-5 115245056 42100120  73144936  37% /data\n"
)

SAMPLE_MEMINFO = (
    "MemTotal:        7812340 kB\n"
    "MemFree:          312456 kB\n"
    "MemAvailable:    3456789 kB\n"
)

SAMPLE_CONNECTIVITY = (
    "Active default network: 100\n"
    "Current Networks:\n"
    "  NetworkAgentInfo{network{100} nc{Transports: WIFI Capabilities: INTERNET&VALIDATED} lp{DnsAddresses: [ /1.1.1.1,/8.8.8.8 ] UsePrivateDns: true}}\n"
    "Status:\n"
)

SAMPLE_FEATURES = (
    "feature:android.hardware.camera\n"
    "feature:android.hardware.microphone\n"
    "feature:android.hardware.audio.output\n"
    "feature:android.hardware.wifi\n"
    "feature:android.hardware.bluetooth\n"
    "feature:android.hardware.touchscreen\n"
)


def _make_full_runner(
    *,
    inventory_rows: str = "PHONE device usb:1-2 transport_id:7",
    version: str = "14\n",
    boot: str = "1\n",
    battery: str = SAMPLE_BATTERY,
    df_out: str = SAMPLE_DF,
    meminfo: str = SAMPLE_MEMINFO,
    connectivity: str = SAMPLE_CONNECTIVITY,
    proxy: str = "null\n",
    frame: bytes | None = None,
    features: str = SAMPLE_FEATURES,
):
    png = _png_bytes() if frame is None else frame

    def runner(cmd, **kwargs):
        args = cmd[1:]
        if args == ["devices", "-l"]:
            return _inventory(inventory_rows)
        if args[:2] == ["-t", "7"]:
            sub = args[2:]
            if sub == ["shell", "getprop", "ro.build.version.release"]:
                return _reply(version)
            if sub == ["shell", "getprop", "sys.boot_completed"]:
                return _reply(boot)
            if sub == ["shell", "dumpsys", "battery"]:
                return _reply(battery)
            if sub == ["shell", "df", "-k", "/data"]:
                return _reply(df_out)
            if sub == ["shell", "cat", "/proc/meminfo"]:
                return _reply(meminfo)
            if sub == ["shell", "dumpsys", "connectivity"]:
                return _reply(connectivity)
            if sub == ["shell", "settings", "get", "global", "http_proxy"]:
                return _reply(proxy)
            if sub == ["exec-out", "screencap", "-p"]:
                return _reply(png)
            if sub == ["shell", "pm", "list", "features"]:
                return _reply(features)
        raise AssertionError(f"Unexpected adb command: {cmd}")

    return Mock(side_effect=runner)


def test_full_phone_diagnostics_with_real_probe_and_privacy_safe_output():
    runner = _make_full_runner()
    probe = USBReadinessProbe("adb", runner)

    result = run_phone_diagnostics(probe, "PHONE")

    assert set(result.keys()) == ALLOWED_RESULT_KEYS
    assert result["device_id"] == "PHONE"
    assert result["status"] == STATUS_SUCCEEDED
    assert result["code"] is None
    assert result["route"] == "usb"
    assert result["safe_retry"] is True
    assert result["battery"] == 85
    assert result["last_ok_step"] == STEP_HARDWARE
    assert [s["id"] for s in result["steps"]] == EXPECTED_STEP_IDS
    assert all(s["status"] == STATUS_SUCCEEDED for s in result["steps"])

    # Все shell/exec-out команды идут строго через -t 7 (никогда -s).
    for call in runner.call_args_list:
        cmd = call.args[0]
        assert "-s" not in cmd
        if len(cmd) > 2 and cmd[1] != "devices":
            assert cmd[1:3] == ["-t", "7"]

    # Проверка приватности: в шагах и сводках нет serial, IP-адресов DNS, SSID.
    serialized_steps = json.dumps(result["steps"])
    assert "PHONE" not in serialized_steps
    assert "1.1.1.1" not in serialized_steps
    assert "8.8.8.8" not in serialized_steps

    hw_step = next(s for s in result["steps"] if s["id"] == STEP_HARDWARE)
    assert hw_step["manual_checks"] == {
        "camera": "not_tested",
        "microphone": "not_tested",
        "speakers": "not_tested",
        "touchscreen": "not_tested",
    }
    net_step = next(s for s in result["steps"] if s["id"] == STEP_NETWORK)
    assert net_step["transport"] == "WIFI"
    assert net_step["dns_count"] == 2
    assert net_step["vpn"] is False
    assert net_step["proxy"] is False
    assert net_step["internet_status"] == "validated"


def test_unified_diagnostics_reports_low_battery_and_continues_all_checks():
    runner = _make_full_runner()
    result = run_phone_diagnostics(USBReadinessProbe("adb", runner), "PHONE", min_battery=90)

    expected = EXPECTED_STEP_IDS.copy()
    expected.insert(expected.index(STEP_BATTERY) + 1, STEP_CHECK_THRESHOLD)
    assert [step["id"] for step in result["steps"]] == expected
    assert result["status"] == STATUS_FAILED
    assert result["code"] == BATTERY_LOW
    assert result["last_ok_step"] == STEP_HARDWARE
    assert result["battery"] == 85
    battery_calls = [call for call in runner.call_args_list if call.args[0][-2:] == ["dumpsys", "battery"]]
    assert len(battery_calls) == 1


@pytest.mark.parametrize(
    ("rows", "expected_code"),
    [
        ("", USB_DISCONNECTED),
        ("PHONE offline usb:1-2 transport_id:7", USB_DISCONNECTED),
        ("PHONE unauthorized usb:1-2 transport_id:7", ADB_UNAUTHORIZED),
        ("PHONE device usb:1-2 transport_id:7\nPHONE device usb:1-3 transport_id:9", PROBE_FAILED),
        ("host:5555 device usb:1-2 transport_id:7", PROBE_FAILED),
    ],
)
def test_initial_usb_failure_stops_immediately(rows, expected_code):
    serial = "host:5555" if "host:5555" in rows else "PHONE"
    runner = Mock(return_value=_inventory(rows))
    probe = USBReadinessProbe("adb", runner)

    result = run_phone_diagnostics(probe, serial)

    assert set(result.keys()) == ALLOWED_RESULT_KEYS
    assert result["status"] == STATUS_FAILED
    assert result["step"] == STEP_TRANSPORT
    assert result["code"] == expected_code
    assert result["last_ok_step"] is None
    assert result["battery"] is None
    assert len(result["steps"]) == 1
    assert result["steps"][0]["id"] == STEP_TRANSPORT
    assert result["steps"][0]["status"] == STATUS_FAILED
    assert runner.call_count == 1


def test_detects_transport_change_mid_diagnostics():
    # Первый вызов devices -l возвращает transport_id:7, второй — transport_id:8.
    calls = {"n": 0}

    def runner(cmd, **kwargs):
        if cmd[1:] == ["devices", "-l"]:
            calls["n"] += 1
            tid = "7" if calls["n"] == 1 else "8"
            return _inventory(f"PHONE device usb:1-2 transport_id:{tid}")
        raise AssertionError(f"Should not execute shell after transport change: {cmd}")

    probe = USBReadinessProbe("adb", Mock(side_effect=runner))
    result = run_phone_diagnostics(probe, "PHONE")

    assert result["status"] == STATUS_FAILED
    assert result["step"] == STEP_ANDROID_VERSION
    assert result["code"] == USB_SESSION_CHANGED
    assert result["safe_retry"] is False
    assert result["last_ok_step"] == STEP_TRANSPORT
    assert calls["n"] == 2


def test_continues_independent_probes_after_required_failure_and_keeps_top_reason():
    runner = _make_full_runner(
        version="invalid-version\n",
        frame=b"not-a-png",
    )
    probe = USBReadinessProbe("adb", runner)

    result = run_phone_diagnostics(probe, "PHONE")

    assert result["status"] == STATUS_FAILED
    # Первая обязательная ошибка — android_version, хотя frame тоже упал.
    assert result["step"] == STEP_ANDROID_VERSION
    assert result["code"] == PROBE_FAILED
    assert result["battery"] == 85
    assert result["last_ok_step"] == STEP_HARDWARE

    by_id = {s["id"]: s for s in result["steps"]}
    assert [s["id"] for s in result["steps"]] == EXPECTED_STEP_IDS
    assert by_id[STEP_ANDROID_VERSION]["status"] == STATUS_FAILED
    assert by_id[STEP_FRAME]["status"] == STATUS_FAILED
    assert by_id[STEP_FRAME]["code"] == INVALID_FRAME
    assert by_id[STEP_BOOT]["status"] == STATUS_SUCCEEDED
    assert by_id[STEP_BATTERY]["status"] == STATUS_SUCCEEDED
    assert by_id[STEP_STORAGE]["status"] == STATUS_SUCCEEDED
    assert by_id[STEP_MEMORY]["status"] == STATUS_SUCCEEDED


def test_unavailable_optional_checks_are_skipped():
    probe = USBReadinessProbe("adb", _make_full_runner(connectivity="", features=""))
    result = run_phone_diagnostics(probe, "PHONE")
    assert result["status"] == STATUS_SUCCEEDED
    by_id = {step["id"]: step for step in result["steps"]}
    assert by_id[STEP_NETWORK]["status"] == STATUS_SKIPPED
    assert by_id[STEP_HARDWARE]["status"] == STATUS_SKIPPED


def test_hardware_timeout_fails_diagnostics():
    probe = USBReadinessProbe("adb", _make_full_runner())
    with patch.object(probe, "hardware_features", side_effect=ProbeError(TIMEOUT)):
        result = run_phone_diagnostics(probe, "PHONE")
    assert result["status"] == STATUS_FAILED
    assert result["step"] == STEP_HARDWARE
    assert result["code"] == TIMEOUT


def test_cancellation_stops_cleanly():
    calls = {"n": 0}

    def cancelled():
        calls["n"] += 1
        return calls["n"] >= 4

    runner = _make_full_runner()
    result = run_phone_diagnostics(USBReadinessProbe("adb", runner), "PHONE", cancelled=cancelled)

    assert result["status"] == STATUS_CANCELLED
    assert result["code"] is None
    assert result["step"] == STEP_BOOT


def test_input_validation():
    with pytest.raises(TypeError):
        run_phone_diagnostics(None, "PHONE")
    with pytest.raises(ValueError):
        run_phone_diagnostics(object(), "   ")


def test_usb_probe_wrapped_df_and_memfree_fallback_and_proxy_on():
    wrapped_df = (
        "Filesystem 1K-blocks Used Available Use% Mounted on\n"
        "/dev/block/platform/soc/by-name/userdata\n"
        "  100000 40000 60000 40% /data\n"
    )
    meminfo_free_only = "MemTotal:        4000000 kB\nMemFree:         1000000 kB\n"
    runner = _make_full_runner(
        df_out=wrapped_df,
        meminfo=meminfo_free_only,
        proxy="127.0.0.1:8888\n",
    )
    probe = USBReadinessProbe("adb", runner)

    storage = probe.storage_info("PHONE", timeout=2)
    assert storage == {"total_bytes": 100000 * 1024, "free_bytes": 60000 * 1024}

    memory = probe.memory_info("PHONE", timeout=2)
    assert memory == {"total_bytes": 4000000 * 1024, "available_bytes": 1000000 * 1024}

    net = probe.network_summary("PHONE", timeout=2)
    assert net["proxy"] is True
    assert "127.0.0.1" not in json.dumps(net)


def test_reports_battery_fault_and_missing_default_network():
    runner = _make_full_runner(
        battery=SAMPLE_BATTERY.replace("health: 2", "health: 3"),
        connectivity="Active default network: none\nCurrent Networks:\nStatus:\n",
    )
    result = run_phone_diagnostics(USBReadinessProbe("adb", runner), "PHONE")
    by_id = {step["id"]: step for step in result["steps"]}
    assert result["status"] == STATUS_FAILED
    assert result["code"] == BATTERY_UNHEALTHY
    assert result["battery"] == 85
    assert by_id[STEP_NETWORK]["code"] == NO_DEFAULT_NETWORK
    assert by_id[STEP_FRAME]["status"] == STATUS_SUCCEEDED
