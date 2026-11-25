"""Тесты очереди фонового запуска scrcpy (ScrcpyLaunchQueue)."""

from __future__ import annotations

import threading
import time
from unittest.mock import MagicMock

import pytest

from desktop.adb_client import DeviceInfo
from desktop.scrcpy_launch_queue import ScrcpyLaunchQueue
from desktop.scrcpy_manager import ScrcpyManager


def make_dev(serial: str, is_network: bool = False, is_ready: bool = True) -> DeviceInfo:
    return DeviceInfo(
        serial=serial,
        state="device" if is_ready else "unauthorized",
        state_display="Готов к работе" if is_ready else "Не авторизован",
        is_network=is_network,
        connection_type="Сетевое (ADB TCP/IP)" if is_network else "USB",
        is_ready=is_ready,
        model=f"Model-{serial}",
    )


def test_launch_queue_fifo_execution():
    """Тест: устройства запускаются строго в порядке FIFO одним воркером."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False

    execution_order = []
    lock = threading.Lock()

    def fake_start(serial, title=None, extra_args=None):
        with lock:
            execution_order.append(serial)
        time.sleep(0.02)
        return True, None

    mock_mgr.start.side_effect = fake_start

    devices = {
        "DEV_1": make_dev("DEV_1"),
        "DEV_2": make_dev("DEV_2"),
        "DEV_3": make_dev("DEV_3"),
    }
    queue = ScrcpyLaunchQueue(mock_mgr, get_device_fn=devices.get)

    try:
        accepted = queue.enqueue(["DEV_1", "DEV_2", "DEV_3"])
        assert accepted == ["DEV_1", "DEV_2", "DEV_3"]

        # Ожидаем завершения всех 3 задач
        start_t = time.time()
        while time.time() - start_t < 2.0:
            fb3 = queue.get_feedback("DEV_3")
            if fb3 and fb3.state == "success":
                break
            time.sleep(0.02)

        with lock:
            assert execution_order == ["DEV_1", "DEV_2", "DEV_3"]

        assert queue.get_feedback("DEV_1").state == "success"
        assert queue.get_feedback("DEV_2").state == "success"
        assert queue.get_feedback("DEV_3").state == "success"
    finally:
        queue.stop()


def test_launch_queue_dedup_queued_and_active():
    """Тест: дедупликация повторно поставленных в очередь и уже активных устройств."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    # DEV_ACTIVE уже активен в менеджере
    mock_mgr.is_running.side_effect = lambda s: s == "DEV_ACTIVE"
    mock_mgr.start.return_value = (True, None)

    devices = {
        "DEV_NORMAL": make_dev("DEV_NORMAL"),
        "DEV_ACTIVE": make_dev("DEV_ACTIVE"),
    }
    queue = ScrcpyLaunchQueue(mock_mgr, get_device_fn=devices.get)

    try:
        # DEV_ACTIVE не должен быть принят
        acc1 = queue.enqueue(["DEV_NORMAL", "DEV_ACTIVE"])
        assert acc1 == ["DEV_NORMAL"]

        # Повторное добавление DEV_NORMAL (уже в очереди или запускается) не должно приниматься
        acc2 = queue.enqueue(["DEV_NORMAL"])
        assert acc2 == []
    finally:
        queue.stop()


def test_launch_queue_excludes_network_devices():
    """Тест: сетевые ADB-устройства строго исключаются из очереди запуска."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False

    devices = {
        "192.168.1.100:5555": make_dev("192.168.1.100:5555", is_network=True),
        "USB_PHONE": make_dev("USB_PHONE", is_network=False),
    }
    queue = ScrcpyLaunchQueue(mock_mgr, get_device_fn=devices.get)

    try:
        accepted = queue.enqueue(["192.168.1.100:5555", "USB_PHONE"])
        assert accepted == ["USB_PHONE"]
        assert queue.is_queued_or_launching("192.168.1.100:5555") is False
    finally:
        queue.stop()


def test_launch_queue_cancellation_while_queued():
    """Тест: отмена устройства до того, как воркер начал его обработку."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False

    slow_barrier = threading.Event()

    def slow_start(serial, title=None, extra_args=None):
        slow_barrier.wait(timeout=2.0)
        return True, None

    mock_mgr.start.side_effect = slow_start

    devices = {
        "DEV_FIRST": make_dev("DEV_FIRST"),
        "DEV_CANCEL": make_dev("DEV_CANCEL"),
        "DEV_THIRD": make_dev("DEV_THIRD"),
    }
    queue = ScrcpyLaunchQueue(mock_mgr, get_device_fn=devices.get)

    try:
        queue.enqueue(["DEV_FIRST", "DEV_CANCEL", "DEV_THIRD"])
        time.sleep(0.05)  # DEV_FIRST начал запускаться и заблокирован на slow_barrier

        # Отменяем DEV_CANCEL, пока он ждет в очереди
        cancelled = queue.cancel(["DEV_CANCEL"])
        assert cancelled == ["DEV_CANCEL"]

        fb_cancel = queue.get_feedback("DEV_CANCEL")
        assert fb_cancel is not None
        assert fb_cancel.state == "cancelled"

        # Разрешаем DEV_FIRST завершиться
        slow_barrier.set()

        start_t = time.time()
        while time.time() - start_t < 2.0:
            fb_third = queue.get_feedback("DEV_THIRD")
            if fb_third and fb_third.state == "success":
                break
            time.sleep(0.02)

        # DEV_CANCEL не должен был запускаться в менеджере!
        called_serials = [call[0][0] for call in mock_mgr.start.call_args_list]
        assert "DEV_FIRST" in called_serials
        assert "DEV_THIRD" in called_serials
        assert "DEV_CANCEL" not in called_serials
    finally:
        slow_barrier.set()
        queue.stop()


def test_launch_queue_cancellation_in_flight():
    """Тест: отмена устройства во время in-flight запуска прерывает процесс."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False

    launch_started = threading.Event()
    allow_finish = threading.Event()

    def in_flight_start(serial, title=None, extra_args=None):
        launch_started.set()
        allow_finish.wait(timeout=2.0)
        return True, None

    mock_mgr.start.side_effect = in_flight_start

    devices = {"DEV_FLY": make_dev("DEV_FLY")}
    queue = ScrcpyLaunchQueue(mock_mgr, get_device_fn=devices.get)

    try:
        queue.enqueue(["DEV_FLY"])
        assert launch_started.wait(timeout=1.0)
        assert queue.get_feedback("DEV_FLY").state == "launching"

        # Отменяем in-flight
        cancelled = queue.cancel(["DEV_FLY"])
        assert cancelled == ["DEV_FLY"]
        mock_mgr.stop.assert_called_with("DEV_FLY")

        allow_finish.set()
        time.sleep(0.05)

        assert queue.get_feedback("DEV_FLY").state == "cancelled"
    finally:
        allow_finish.set()
        queue.stop()


def test_launch_queue_revalidates_target_disconnection():
    """Тест: ревалидация — если устройство отключилось до старта, запуск завершается ошибкой."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False

    # Имитируем, что устройство исчезло из списка
    queue = ScrcpyLaunchQueue(mock_mgr, get_device_fn=lambda s: None)

    try:
        queue.enqueue(["DISCONNECTED_DEV"])
        start_t = time.time()
        while time.time() - start_t < 1.0:
            fb = queue.get_feedback("DISCONNECTED_DEV")
            if fb and fb.state == "failed":
                break
            time.sleep(0.02)

        fb = queue.get_feedback("DISCONNECTED_DEV")
        assert fb is not None
        assert fb.state == "failed"
        assert "не найдено" in (fb.error or "")
        mock_mgr.start.assert_not_called()
    finally:
        queue.stop()


def test_launch_queue_respects_preview_video_handoff():
    """Тест: воркер ждет остановки видеопотока предварительного просмотра перед стартом."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False
    mock_mgr.start.return_value = (True, None)

    video_active = True
    start_called_time = None
    video_stopped_time = None

    def fake_video_active(serial):
        return video_active

    def fake_start(serial, title=None, extra_args=None):
        nonlocal start_called_time
        start_called_time = time.time()
        return True, None

    mock_mgr.start.side_effect = fake_start

    devices = {"DEV_VIDEO": make_dev("DEV_VIDEO")}
    queue = ScrcpyLaunchQueue(
        mock_mgr,
        get_device_fn=devices.get,
        is_video_active_fn=fake_video_active,
    )

    try:
        queue.enqueue(["DEV_VIDEO"])
        time.sleep(0.1)

        # Пока видео активно — start не должен быть вызван!
        mock_mgr.start.assert_not_called()

        # Видео останавливается
        video_stopped_time = time.time()
        video_active = False

        start_t = time.time()
        while time.time() - start_t < 1.0:
            if mock_mgr.start.called:
                break
            time.sleep(0.02)

        mock_mgr.start.assert_called_once_with("DEV_VIDEO", title="Model-DEV VIDEO")
        assert start_called_time >= video_stopped_time
    finally:
        queue.stop()


@pytest.mark.parametrize("extra_args", [(), ("--stay-awake",)])
def test_launch_queue_partial_success_and_retry_failed(extra_args):
    """Тест: частичный успех в пачке, сохранение ошибок и повтор неудачных."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False

    def selective_start(serial, title=None, extra_args=None):
        if serial == "FAIL_DEV":
            return False, "Could not connect to device"
        return True, None

    mock_mgr.start.side_effect = selective_start

    devices = {
        "OK_1": make_dev("OK_1"),
        "FAIL_DEV": make_dev("FAIL_DEV"),
        "OK_2": make_dev("OK_2"),
    }
    queue = ScrcpyLaunchQueue(mock_mgr, get_device_fn=devices.get)

    try:
        queue.enqueue(["OK_1", "FAIL_DEV", "OK_2"], extra_args=extra_args)

        start_t = time.time()
        while time.time() - start_t < 2.0:
            fb2 = queue.get_feedback("OK_2")
            if fb2 and fb2.state == "success":
                break
            time.sleep(0.02)

        assert queue.get_feedback("OK_1").state == "success"
        assert queue.get_feedback("FAIL_DEV").state == "failed"
        assert "Could not connect" in (queue.get_feedback("FAIL_DEV").error or "")
        assert queue.get_feedback("OK_2").state == "success"

        assert queue.get_failed_serials() == ["FAIL_DEV"]

        # Повтор неудачных (теперь запуск успешен)
        mock_mgr.start.side_effect = lambda s, title=None, extra_args=None: (True, None)
        retried = queue.retry_failed()
        assert retried == ["FAIL_DEV"]

        start_t = time.time()
        while time.time() - start_t < 1.0:
            fb_retry = queue.get_feedback("FAIL_DEV")
            if fb_retry and fb_retry.state == "success":
                break
            time.sleep(0.02)

        assert queue.get_feedback("FAIL_DEV").state == "success"
        if extra_args:
            mock_mgr.start.assert_called_with("FAIL_DEV", title="Model-FAIL DEV", extra_args=list(extra_args))
        else:
            mock_mgr.start.assert_called_with("FAIL_DEV", title="Model-FAIL DEV")
        assert queue.get_failed_serials() == []
    finally:
        queue.stop()


def test_launch_queue_stop_on_shutdown():
    """Тест: остановка очереди при выходе останавливает воркер и отменяет задачи."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False

    devices = {"DEV_A": make_dev("DEV_A"), "DEV_B": make_dev("DEV_B")}
    queue = ScrcpyLaunchQueue(mock_mgr, get_device_fn=devices.get)

    queue.enqueue(["DEV_A", "DEV_B"])
    queue.stop()

    assert queue._running is False
    assert queue.get_queued_serials() == []


def test_launch_queue_no_tk_dependency():
    """Тест: очередь запуска работает без инициализации Tk и в потоке без Tk."""
    import sys
    # Проверяем, что модуль scrcpy_launch_queue не импортирует tkinter
    assert "tkinter" not in sys.modules.get("desktop.scrcpy_launch_queue", {}).__dict__

    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False
    mock_mgr.start.return_value = (True, None)

    devs = {"DEV_NO_TK": make_dev("DEV_NO_TK")}
    q = ScrcpyLaunchQueue(mock_mgr, get_device_fn=devs.get)
    try:
        q.enqueue(["DEV_NO_TK"])
        start_t = time.time()
        while time.time() - start_t < 1.0:
            fb = q.get_feedback("DEV_NO_TK")
            if fb and fb.state == "success":
                break
            time.sleep(0.02)
        assert q.get_feedback("DEV_NO_TK").state == "success"
    finally:
        q.stop()


def test_launch_queue_cleans_in_flight_started_process_on_cancel():
    """Тест: если manager.start завершился успехом ПОСЛЕ отмены задачи, процесс останавливается и окно не утекает."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False

    launch_started = threading.Event()
    allow_finish = threading.Event()

    def in_flight_start(serial, title=None, extra_args=None):
        launch_started.set()
        allow_finish.wait(timeout=2.0)
        return True, None

    mock_mgr.start.side_effect = in_flight_start

    devices = {"DEV_LEAK": make_dev("DEV_LEAK")}
    queue = ScrcpyLaunchQueue(mock_mgr, get_device_fn=devices.get)

    try:
        queue.enqueue(["DEV_LEAK"])
        assert launch_started.wait(timeout=1.0)

        # Отменяем in-flight задачу
        mock_mgr.stop.reset_mock()
        queue.cancel(["DEV_LEAK"])
        # Первый вызов stop из cancel()
        assert mock_mgr.stop.call_count == 1

        # Разрешаем start() завершиться успехом (вернув ok=True)
        allow_finish.set()

        start_t = time.time()
        while time.time() - start_t < 1.0:
            if mock_mgr.stop.call_count >= 2:
                break
            time.sleep(0.02)

        # Воркер ОБЯЗАН повторно вызвать stop(serial), очищая in-flight результат, чтобы не было утечки окна
        assert mock_mgr.stop.call_count >= 2
        mock_mgr.stop.assert_called_with("DEV_LEAK")
        assert queue.get_feedback("DEV_LEAK").state == "cancelled"
    finally:
        allow_finish.set()
        queue.stop()


def test_launch_queue_revalidates_and_stops_if_disconnected_during_launch():
    """Тест: если устройство отключилось во время старта, процесс останавливается и сообщается об ошибке."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False

    device_connected = True

    def get_dev(serial):
        if not device_connected:
            return None
        return make_dev(serial)

    launch_started = threading.Event()
    allow_finish = threading.Event()

    def in_flight_start(serial, title=None, extra_args=None):
        launch_started.set()
        allow_finish.wait(timeout=2.0)
        return True, None

    mock_mgr.start.side_effect = in_flight_start

    queue = ScrcpyLaunchQueue(mock_mgr, get_device_fn=get_dev)

    try:
        queue.enqueue(["DEV_DISC_MID"])
        assert launch_started.wait(timeout=1.0)

        # Устройство отключилось во время запуска
        device_connected = False
        allow_finish.set()

        start_t = time.time()
        while time.time() - start_t < 1.0:
            fb = queue.get_feedback("DEV_DISC_MID")
            if fb and fb.state == "failed":
                break
            time.sleep(0.02)

        # Менеджер должен был остановить процесс scrcpy
        mock_mgr.stop.assert_called_with("DEV_DISC_MID")
        fb = queue.get_feedback("DEV_DISC_MID")
        assert fb is not None
        assert fb.state == "failed"
        assert "отключено или не готово" in (fb.error or "")
    finally:
        allow_finish.set()
        queue.stop()


def test_launch_queue_cleans_in_flight_on_queue_stop():
    """Тест: вызов stop() для очереди во время in-flight запуска останавливает созданный процесс."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False

    launch_started = threading.Event()
    allow_finish = threading.Event()

    def in_flight_start(serial, title=None, extra_args=None):
        launch_started.set()
        allow_finish.wait(timeout=2.0)
        return True, None

    mock_mgr.start.side_effect = in_flight_start

    devices = {"DEV_STOP_MID": make_dev("DEV_STOP_MID")}
    queue = ScrcpyLaunchQueue(mock_mgr, get_device_fn=devices.get)

    queue.enqueue(["DEV_STOP_MID"])
    assert launch_started.wait(timeout=1.0)

    # Останавливаем очередь (приложение закрывается)
    mock_mgr.stop.reset_mock()
    allow_finish.set()
    queue.stop()

    # stop() должен вызвать stop(serial)
    mock_mgr.stop.assert_called_with("DEV_STOP_MID")


def test_launch_queue_rejects_handoff_when_preview_still_active_after_deadline():
    """Тест: если предпросмотр удерживает поток дольше дедлайна, запуск scrcpy отклоняется."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False
    mock_mgr.start.return_value = (True, None)

    devices = {"DEV_1": make_dev("DEV_1")}
    queue = ScrcpyLaunchQueue(
        mock_mgr,
        get_device_fn=devices.get,
        is_video_active_fn=lambda s: True,
        handoff_timeout_s=0.05,
    )

    try:
        accepted = queue.enqueue(["DEV_1"])
        assert accepted == ["DEV_1"]

        start_t = time.time()
        fb = None
        while time.time() - start_t < 2.0:
            fb = queue.get_feedback("DEV_1")
            if fb and fb.state == "failed":
                break
            time.sleep(0.02)

        assert fb is not None
        assert fb.state == "failed"
        assert fb.error is not None and "Предпросмотр" in fb.error
        mock_mgr.start.assert_not_called()
    finally:
        queue.stop()


def test_launch_queue_rejects_inspector_active_serial_in_enqueue_and_worker():
    """Тест: устройство во встроенном инспекторе отклоняется при постановке в очередь и в воркере."""
    mock_mgr = MagicMock(spec=ScrcpyManager)
    mock_mgr.is_running.return_value = False
    mock_mgr.start.return_value = (True, None)

    active_in_inspector: set[str] = {"DEV_INSP"}
    release_blocker = threading.Event()

    def slow_start(serial, title=None, extra_args=None):
        if serial == "DEV_BLOCKER":
            release_blocker.wait(timeout=2.0)
        return True, None

    mock_mgr.start.side_effect = slow_start

    devices = {
        "DEV_INSP": make_dev("DEV_INSP"),
        "DEV_BLOCKER": make_dev("DEV_BLOCKER"),
        "DEV_2": make_dev("DEV_2"),
    }
    queue = ScrcpyLaunchQueue(
        mock_mgr,
        get_device_fn=devices.get,
        is_inspector_active_fn=lambda s: s in active_in_inspector,
    )

    try:
        # DEV_INSP уже в инспекторе — не принимается в очередь
        assert queue.enqueue(["DEV_INSP"]) == []

        # Ставим DEV_BLOCKER и DEV_2; пока DEV_BLOCKER запускается, DEV_2 открывается в инспекторе
        assert queue.enqueue(["DEV_BLOCKER", "DEV_2"]) == ["DEV_BLOCKER", "DEV_2"]
        active_in_inspector.add("DEV_2")
        release_blocker.set()

        start_t = time.time()
        fb2 = None
        while time.time() - start_t < 2.0:
            fb2 = queue.get_feedback("DEV_2")
            if fb2 and fb2.state == "failed":
                break
            time.sleep(0.02)

        assert fb2 is not None
        assert fb2.state == "failed"
        assert fb2.error is not None and "инспекторе" in fb2.error
    finally:
        release_blocker.set()
        queue.stop()
