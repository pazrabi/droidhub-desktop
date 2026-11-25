"""Тесты главного контроллера: неблокирующее обновление, фильтрация сетевых устройств."""

from __future__ import annotations

from dataclasses import replace
import queue
import threading
import time
from unittest.mock import MagicMock, patch

import pytest

from desktop.adb_client import AdbClientError, DeviceInfo
from desktop.binaries import BinaryInfo
from desktop.controller import AppController
from desktop.hub_client import HubClientError, HubDevice


def make_device(
    serial: str,
    state: str = "device",
    is_network: bool = False,
    model: str = "Pixel",
) -> DeviceInfo:
    """Вспомогательная функция для создания тестового DeviceInfo."""
    return DeviceInfo(
        serial=serial,
        state=state,
        state_display="Готов к работе" if state == "device" else "Не авторизован",
        is_network=is_network,
        connection_type="Сетевое (ADB TCP/IP)" if is_network else "USB",
        is_ready=(state == "device"),
        model=model,
    )


def test_controller_initialization_with_binaries():
    """Проверка инициализации контроллера и обнаружения путей."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/bin/adb", version="1.0")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/bin/scrcpy", version="2.0")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            assert ctrl.adb_info.found is True
            assert ctrl.scrcpy_info.found is True
            assert ctrl.adb_client.adb_path == "/bin/adb"
            assert ctrl.scrcpy_manager.scrcpy_path == "/bin/scrcpy"
            assert ctrl.scrcpy_manager.adb_path == "/bin/adb"


def test_controller_refresh_sync_success():
    """Проверка синхронного обновления списка устройств."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/bin/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/bin/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()

            dev1 = make_device("USB_PHONE_1")
            dev2 = make_device("USB_PHONE_2")
            ctrl.adb_client.list_devices = MagicMock(return_value=[dev1, dev2])

            devices, err = ctrl.refresh_devices_sync()
            assert err is None
            assert len(devices) == 2
            assert ctrl.get_device("USB_PHONE_1") is not None


def test_controller_refresh_sync_no_adb():
    """Проверка сообщения об ошибке при отсутствии ADB."""
    fake_adb = BinaryInfo(name="adb", found=False, error="ADB не найден")
    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=BinaryInfo(name="scrcpy", found=True)):
            ctrl = AppController()
            devices, err = ctrl.refresh_devices_sync()
            assert len(devices) == 0
            assert "ADB не найдена" in (err or "")


def test_failed_adb_refresh_invalidates_devices_until_next_success():
    adb = BinaryInfo(name="adb", found=True, path="/bin/adb")
    with patch("desktop.controller.find_adb", return_value=adb):
        ctrl = AppController()
    try:
        device = make_device("USB_PHONE")
        ctrl.adb_client.list_devices = MagicMock(side_effect=[[device], OSError("ADB unavailable"), [device]])
        assert ctrl.refresh_devices_sync() == ([device], None)
        with (
            patch.object(ctrl.launch_queue, "get_queued_serials", return_value=[device.serial]),
            patch.object(ctrl.launch_queue, "cancel") as cancel,
        ):
            devices, error = ctrl.refresh_devices_sync()
            assert devices == [] and error
            cancel.assert_called_once_with([device.serial])
        assert ctrl.get_device(device.serial) is None
        assert ctrl.refresh_devices_sync() == ([device], None)
        assert ctrl.get_device(device.serial) is device
    finally:
        ctrl.launch_queue.stop()


def test_controller_refresh_async_non_blocking():
    """Проверка неблокирующего обновления в фоновом потоке."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/bin/adb")
    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=BinaryInfo(name="scrcpy", found=True)):
            ctrl = AppController()
            ctrl.adb_client.list_devices = MagicMock(return_value=[make_device("DEV1")])

            results: list[list[DeviceInfo]] = []

            def on_success(devs: list[DeviceInfo]) -> None:
                results.append(devs)

            started = ctrl.refresh_devices_async(on_success=on_success)
            assert started is True

            # Ждем завершения фонового потока
            for _ in range(20):
                if results:
                    break
                time.sleep(0.05)

            assert len(results) == 1
            assert results[0][0].serial == "DEV1"


def test_controller_refuse_unauthorized_and_offline():
    """Контроллер запрещает запуск scrcpy для неавторизованных или офлайн телефонов."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/bin/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/bin/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()

            unauth = make_device("UNAUTH_DEV", state="unauthorized")
            offline = make_device("OFFLINE_DEV", state="offline")

            ctrl._devices = [unauth, offline]

            # Попытка запуска для неавторизованного
            ok1, msg1 = ctrl.start_device_scrcpy("UNAUTH_DEV")
            assert ok1 is False
            assert "не авторизовано" in msg1
            assert "Разрешить отладку по USB" in msg1

            # Попытка запуска для офлайн устройства
            ok2, msg2 = ctrl.start_device_scrcpy("OFFLINE_DEV")
            assert ok2 is False
            assert "офлайне" in msg2


def test_controller_start_selected_usb_strictly_skips_network_devices():
    """КРИТИЧЕСКИЙ ТЕСТ: сетевые ADB-устройства никогда не открываются автоматически!"""
    fake_adb = BinaryInfo(name="adb", found=True, path="/bin/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/bin/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()

            usb_ready = make_device("USB_DEV_OK", state="device", is_network=False)
            net_ready = make_device("192.168.1.55:5555", state="device", is_network=True)
            usb_unauth = make_device("USB_UNAUTH", state="unauthorized", is_network=False)

            ctrl._devices = [usb_ready, net_ready, usb_unauth]

            # Мокаем запуск в ScrcpyManager
            ctrl.scrcpy_manager.start = MagicMock(return_value=(True, None))

            # Передаем все 3 серийника в запуск выбранных
            started_count, messages = ctrl.start_selected_usb_devices(
                ["USB_DEV_OK", "192.168.1.55:5555", "USB_UNAUTH"]
            )

            # Только 1 (USB_DEV_OK) должен быть запущен!
            assert started_count == 1
            ctrl.scrcpy_manager.start.assert_called_once_with("USB_DEV_OK", title="Pixel")

            # Проверяем сообщения
            msg_text = " ".join(messages)
            assert "сетевые ADB-устройства не открываются автоматически" in msg_text
            assert "не готов" in msg_text or "статус" in msg_text
            assert "Запущено окно для" in msg_text


def test_controller_shutdown():
    """Проверка корректного закрытия всех процессов при вызове shutdown."""
    ctrl = AppController()
    ctrl.scrcpy_manager.stop_all = MagicMock(return_value=3)
    ctrl.shutdown()
    ctrl.scrcpy_manager.stop_all.assert_called_once()


def test_controller_hub_fetch_sync_success():
    """Проверка успешного синхронного получения устройств с удалённого сервера DroidHub."""
    fake_devices = [
        HubDevice(
            id="hub_dev_1",
            name="Pixel 8 Pro",
            online=True,
            battery=88,
            temperature=32.5,
            screen_on=True,
            charging=False,
        ),
        HubDevice(
            id="hub_dev_2",
            name="Samsung S23",
            online=False,
            battery=45,
            temperature=26.0,
            screen_on=False,
            charging=True,
        ),
    ]

    ctrl = AppController()
    with patch("desktop.controller.HubClient") as mock_client_cls:
        mock_instance = mock_client_cls.return_value
        mock_instance.list_devices.return_value = fake_devices

        devices, err = ctrl.fetch_hub_devices_sync("https://hub.example.com", "secret-token-123")

        mock_client_cls.assert_called_once_with(
            base_url="https://hub.example.com",
            token="secret-token-123",
            timeout=5.0,
        )
        assert err is None
        assert len(devices) == 2
        assert devices[0].id == "hub_dev_1"
        assert devices[0].battery == 88
        assert ctrl.hub_devices == fake_devices
        assert ctrl.get_hub_device("hub_dev_1") == fake_devices[0]
        assert ctrl.get_hub_device("non_existent") is None


def test_controller_hub_fetch_sync_error_and_token_not_exposed(caplog):
    """Проверка обработки ошибок сервера и защита от раскрытия токена в сообщении и логах."""
    import logging
    ctrl = AppController()
    secret_token = "ultra-secret-bearer-token-456"

    with caplog.at_level(logging.DEBUG):
        # 1. Ошибка HubClientError
        with patch("desktop.controller.HubClient") as mock_client_cls:
            mock_instance = mock_client_cls.return_value
            mock_instance.list_devices.side_effect = HubClientError(
                f"Ошибка авторизации с токеном {secret_token}: 401 Unauthorized"
            )

            devices, err = ctrl.fetch_hub_devices_sync("https://hub.example.com", secret_token)

            assert len(devices) == 0
            assert err is not None
            assert secret_token not in err
            assert "***" in err
            assert secret_token not in caplog.text

        caplog.clear()

        # 2. Непредвиденное исключение
        with patch("desktop.controller.HubClient") as mock_client_cls:
            mock_instance = mock_client_cls.return_value
            mock_instance.list_devices.side_effect = RuntimeError(
                f"Сетевой сбой при отправке {secret_token}"
            )

            devices, err = ctrl.fetch_hub_devices_sync("https://hub.example.com", secret_token)

            assert len(devices) == 0
            assert err is not None
            assert secret_token not in err
            # Секретный токен не должен попадать в логи даже при RuntimeError
            assert secret_token not in caplog.text


def test_controller_hub_fetch_empty_url_or_token():
    """Проверка валидации: при пустом URL или токене запросы не выполняются."""
    ctrl = AppController()

    with patch("desktop.controller.HubClient") as mock_client_cls:
        # Пустой URL
        devs1, err1 = ctrl.fetch_hub_devices_sync("", "token")
        assert len(devs1) == 0
        assert "Укажите URL" in (err1 or "")
        mock_client_cls.assert_not_called()

        # Пустой токен
        devs2, err2 = ctrl.fetch_hub_devices_sync("https://hub.example.com", "   ")
        assert len(devs2) == 0
        assert "Укажите токен" in (err2 or "")
        mock_client_cls.assert_not_called()


def test_controller_hub_separation_from_usb_devices():
    """КРИТИЧЕСКИЙ ТЕСТ: локальные USB и сетевые устройства хаба не смешиваются и не объединяются по имени."""
    ctrl = AppController()

    # Добавляем локальное USB-устройство
    usb_dev = make_device("SAME_ID_999", state="device", is_network=False, model="Pixel Phone")
    ctrl._devices = [usb_dev]

    # Добавляем устройство хаба с тем же ID и похожим именем
    hub_dev = HubDevice(
        id="SAME_ID_999",
        name="Pixel Phone",
        online=True,
        battery=95,
        temperature=30.0,
        screen_on=True,
    )
    with patch("desktop.controller.HubClient") as mock_client_cls:
        mock_instance = mock_client_cls.return_value
        mock_instance.list_devices.return_value = [hub_dev]
        ctrl.fetch_hub_devices_sync("https://hub.example.com", "token123")

    # Списки строго разделены
    assert len(ctrl.devices) == 1
    assert isinstance(ctrl.devices[0], DeviceInfo)
    assert ctrl.devices[0].serial == "SAME_ID_999"

    assert len(ctrl.hub_devices) == 1
    assert isinstance(ctrl.hub_devices[0], HubDevice)
    assert ctrl.hub_devices[0].id == "SAME_ID_999"

    # get_device ищет только среди USB
    found_usb = ctrl.get_device("SAME_ID_999")
    assert isinstance(found_usb, DeviceInfo)
    assert found_usb.model == "Pixel Phone"

    # get_hub_device ищет только среди хаба
    found_hub = ctrl.get_hub_device("SAME_ID_999")
    assert isinstance(found_hub, HubDevice)
    assert found_hub.battery == 95

    # Устройство, существующее только в хабе, не видно в USB
    only_hub = HubDevice(id="HUB_ONLY_ID", name="Remote Pixel")
    with patch("desktop.controller.HubClient") as mock_client_cls:
        mock_instance = mock_client_cls.return_value
        mock_instance.list_devices.return_value = [hub_dev, only_hub]
        ctrl.fetch_hub_devices_sync("https://hub.example.com", "token123")

    assert ctrl.get_device("HUB_ONLY_ID") is None
    # Запуск USB scrcpy не находит устройства, существующие только в хабе
    started, msgs = ctrl.start_selected_usb_devices(["HUB_ONLY_ID"])
    assert started == 0
    assert any("не найдено" in m for m in msgs)


def test_controller_hub_fetch_async_non_blocking_and_queue():
    """Проверка асинхронного фонового обновления хаба через очередь и коллбэки."""
    ctrl = AppController()
    fake_devices = [
        HubDevice(id="async_dev", name="Async Phone", online=True, battery=60, temperature=28.5, screen_on=False)
    ]

    with patch("desktop.controller.HubClient") as mock_client_cls:
        mock_instance = mock_client_cls.return_value
        mock_instance.list_devices.return_value = fake_devices

        q = queue.Queue()
        success_calls = []

        def on_success(devs, rid):
            success_calls.append((devs, rid))

        req_id = ctrl.fetch_hub_devices_async(
            base_url="https://hub.example.com",
            token="token123",
            result_queue=q,
            on_success=on_success,
        )

        assert req_id > 0

        # Ждем результат из очереди
        item = q.get(timeout=2.0)
        res_rid, res_devs, res_err = item
        assert res_rid == req_id
        assert len(res_devs) == 1
        assert res_err is None

        # Проверяем вызов коллбэка
        for _ in range(20):
            if success_calls:
                break
            time.sleep(0.05)
        assert len(success_calls) == 1
        assert success_calls[0][1] == req_id


def test_controller_hub_fetch_async_ignores_stale_requests():
    """Устаревшие фоновые запросы должны игнорироваться и не перетирать актуальные данные."""
    ctrl = AppController()

    ready_event = threading.Event()
    finish_event = threading.Event()

    def slow_list_devices():
        ready_event.set()
        finish_event.wait(timeout=2.0)
        return [HubDevice(id="stale_dev", name="Stale")]

    with patch("desktop.controller.HubClient") as mock_client_cls:
        mock_instance = mock_client_cls.return_value
        mock_instance.list_devices.side_effect = slow_list_devices

        q = queue.Queue()
        stale_calls = []

        # Запускаем медленный запрос #1
        rid1 = ctrl.fetch_hub_devices_async(
            "https://hub.example.com",
            "token1",
            result_queue=q,
            on_success=lambda devs, rid: stale_calls.append(rid),
        )

        assert ready_event.wait(timeout=1.0)

        # Симулируем новый запрос #2 (он увеличивает request_id)
        with ctrl._hub_refresh_lock:
            ctrl._hub_request_id += 1

        # Разрешаем запросу #1 завершиться
        finish_event.set()
        time.sleep(0.2)

        # Очередь должна быть пуста, коллбэк запроса #1 не вызван
        assert q.empty()
        assert len(stale_calls) == 0
        # КРИТИЧНО: состояние контроллера НЕ должно обновиться данными от отменённого запроса!
        assert len(ctrl.hub_devices) == 0
        assert ctrl.get_hub_device("stale_dev") is None


def test_controller_hub_shutdown_invalidates_in_flight():
    """При вызове shutdown запросы в полете признаются устаревшими."""
    ctrl = AppController()
    ctrl.scrcpy_manager.stop_all = MagicMock(return_value=0)

    ready_event = threading.Event()
    finish_event = threading.Event()

    def slow_list():
        ready_event.set()
        finish_event.wait(timeout=2.0)
        return [HubDevice(id="dev_shutdown", name="Shutdown Dev")]

    with patch("desktop.controller.HubClient") as mock_client_cls:
        mock_instance = mock_client_cls.return_value
        mock_instance.list_devices.side_effect = slow_list

        q = queue.Queue()
        ctrl.fetch_hub_devices_async("https://hub.example.com", "token", result_queue=q)

        assert ready_event.wait(timeout=1.0)
        # Вызываем shutdown
        ctrl.shutdown()
        assert ctrl.scrcpy_manager.stop_all.called

        # Разрешаем завершиться потоку
        finish_event.set()
        time.sleep(0.2)

        # Результат отброшен, состояние контроллера не загрязнено
        assert q.empty()
        assert len(ctrl.hub_devices) == 0
        assert ctrl.get_hub_device("dev_shutdown") is None


def test_controller_hub_fetch_async_stale_preserves_previous_active_devices():
    """Устаревший фоновый запрос не затирает ранее успешно полученные устройства."""
    ctrl = AppController()
    old_dev = HubDevice(id="active_dev", name="Active Phone")
    ctrl._hub_devices = [old_dev]

    ready_event = threading.Event()
    finish_event = threading.Event()

    def slow_list():
        ready_event.set()
        finish_event.wait(timeout=2.0)
        return [HubDevice(id="stale_dev", name="Stale Phone")]

    with patch("desktop.controller.HubClient") as mock_client_cls:
        mock_instance = mock_client_cls.return_value
        mock_instance.list_devices.side_effect = slow_list

        q = queue.Queue()
        rid = ctrl.fetch_hub_devices_async("https://hub.example.com", "token", result_queue=q)
        assert ready_event.wait(timeout=1.0)

        # Новый запрос или отмена
        with ctrl._hub_refresh_lock:
            ctrl._hub_request_id += 1

        finish_event.set()
        time.sleep(0.2)

        assert q.empty()
        # Старые активные устройства сохранены!
        assert ctrl.hub_devices == [old_dev]


@pytest.fixture
def scrcpy_controller():
    with (
        patch("desktop.controller.find_adb", return_value=BinaryInfo(name="adb", found=True, path="/fake/adb")),
        patch("desktop.controller.find_scrcpy", return_value=BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")),
    ):
        ctrl = AppController()
    finished = threading.Event()
    ctrl.launch_queue.on_status_change = lambda *_: finished.set()
    try:
        yield ctrl, finished
    finally:
        ctrl.launch_queue.stop()


@pytest.mark.parametrize(("case", "failure"), [
    ("same", None),
    ("changed", "USB-подключение изменилось"),
    ("duplicate", "несколько подключений"),
    ("adb_error", "свежий список ADB"),
    ("disconnected", "Телефон отключён"),
    ("unauthorized", "Разрешите отладку"),
    ("offline", "не отвечает по ADB"),
    ("no_usb", "не готов к управлению по USB"),
    ("network", "не готов к управлению по USB"),
    ("emulator", "не готов к управлению по USB"),
    ("no_expected", "USB-подключение не подтверждено"),
])
def test_controller_revalidates_scrcpy_target_with_fresh_adb(scrcpy_controller, case, failure):
    ctrl, finished = scrcpy_controller
    serial = "emulator-5554" if case == "emulator" else "PHONE_A"
    chosen = replace(make_device(serial), transport_id="7", usb_info="1-2")
    ctrl._devices = [replace(chosen, transport_id=None) if case == "no_expected" else chosen]
    unplugged = replace(chosen, transport_id="8", state="offline", is_ready=False)
    fresh = {
        "changed": [replace(chosen, transport_id="9")],
        "duplicate": [chosen, unplugged],
        "disconnected": [],
        "unauthorized": [replace(chosen, state="unauthorized", is_ready=False)],
        "offline": [replace(chosen, state="offline", is_ready=False)],
        "no_usb": [replace(chosen, usb_info=None)],
        "network": [replace(chosen, is_network=True)],
    }.get(case, [chosen])

    with (
        patch.object(ctrl.adb_client, "list_devices", return_value=fresh) as read_adb,
        patch.object(ctrl.scrcpy_manager, "start", return_value=(True, None)) as start,
    ):
        if case == "adb_error":
            read_adb.side_effect = AdbClientError("не удалось прочитать список")
        assert ctrl.enqueue_device_scrcpy(chosen.serial)
        assert finished.wait(5)
        item = ctrl.launch_queue.get_feedback(chosen.serial)
        if case == "no_expected":
            read_adb.assert_not_called()
        else:
            read_adb.assert_called_once_with()
        if failure is None:
            assert item.state == "success"
            start.assert_called_once()
        else:
            assert item.state == "failed"
            assert failure in item.error
            start.assert_not_called()


def test_scrcpy_retry_keeps_transport_until_explicit_new_launch(scrcpy_controller):
    ctrl, finished = scrcpy_controller
    chosen = replace(make_device("PHONE_A"), transport_id="7", usb_info="1-2")
    replacement = replace(chosen, transport_id="9")
    ctrl._devices = [chosen]
    handoff = threading.Event()
    resume = threading.Event()

    def finish_handoff(_serial):
        handoff.set()
        assert resume.wait(5)
        return False

    ctrl.launch_queue.is_video_active_fn = finish_handoff
    with (
        patch.object(ctrl.adb_client, "list_devices", return_value=[replacement]),
        patch.object(ctrl.scrcpy_manager, "start", return_value=(True, None)) as start,
    ):
        try:
            assert ctrl.launch_queue.enqueue(chosen.serial, extra_args=["--stay-awake"])
            assert handoff.wait(5)
            ctrl._devices = [replacement]
        finally:
            resume.set()
        assert finished.wait(5)
        assert ctrl.launch_queue.get_feedback(chosen.serial).state == "failed"

        finished.clear()
        assert ctrl.launch_queue.retry_failed(chosen.serial) == [chosen.serial]
        assert finished.wait(5)
        assert ctrl.launch_queue.get_feedback(chosen.serial).expected_transport == "7"
        assert ctrl.launch_queue.get_feedback(chosen.serial).state == "failed"
        start.assert_not_called()

        finished.clear()
        assert ctrl.enqueue_device_scrcpy(chosen.serial)
        assert finished.wait(5)
        assert ctrl.launch_queue.get_feedback(chosen.serial).expected_transport == "9"
        assert ctrl.launch_queue.get_feedback(chosen.serial).state == "success"
        start.assert_called_once()


def test_scrcpy_cancel_during_fresh_adb_read_does_not_start(scrcpy_controller):
    ctrl, finished = scrcpy_controller
    chosen = replace(make_device("PHONE_A"), transport_id="7", usb_info="1-2")
    ctrl._devices = [chosen]
    reading = threading.Event()
    resume = threading.Event()

    def read_devices():
        reading.set()
        assert resume.wait(5)
        return [chosen]

    with (
        patch.object(ctrl.adb_client, "list_devices", side_effect=read_devices),
        patch.object(ctrl.scrcpy_manager, "start") as start,
    ):
        try:
            assert ctrl.enqueue_device_scrcpy(chosen.serial)
            assert reading.wait(5)
            assert ctrl.launch_queue.cancel(chosen.serial) == [chosen.serial]
        finally:
            resume.set()
        assert finished.wait(5)
        assert ctrl.launch_queue.get_feedback(chosen.serial).state == "cancelled"
        start.assert_not_called()
