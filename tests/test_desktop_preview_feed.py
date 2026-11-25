from dataclasses import replace
from pathlib import Path
from unittest.mock import patch

from desktop.adb_client import DeviceInfo
from desktop.preview_feed import PreviewFeed


def usb_device(serial: str) -> DeviceInfo:
    return DeviceInfo(
        serial=serial,
        state="device",
        state_display="Готов к работе",
        is_network=False,
        connection_type="USB",
        is_ready=True,
        usb_info=f"port-{serial}",
        transport_id="1",
    )


def test_failed_video_uses_snapshots_until_video_recovers():
    realme = usb_device("realme")
    redmi = usb_device("redmi")
    with (
        patch("desktop.preview_feed.find_preview_server", return_value=Path("scrcpy-server")),
        patch("desktop.preview_feed.find_spec", return_value=object()),
        patch("desktop.preview_feed.VideoPreviewWorker") as video_factory,
        patch("desktop.preview_feed.USBPreviewWorker") as snapshot_factory,
    ):
        feed = PreviewFeed("adb", "scrcpy", "scrcpy 5.0.1")
        video = video_factory.return_value
        snapshots = snapshot_factory.return_value
        feed.update_devices([realme, redmi])
        video.update_devices.assert_called_once_with([realme, redmi])
        snapshots.update_devices.assert_called_once_with([])

        video.drain.return_value = {"realme": b"video-realme", "redmi": None}
        snapshots.drain.return_value = {"redmi": b"snapshot-redmi"}
        assert feed.drain() == {"realme": b"video-realme", "redmi": b"snapshot-redmi"}
        snapshots.update_devices.assert_called_with([redmi])

        video.drain.return_value = {"redmi": b"video-redmi"}
        assert feed.drain() == {"redmi": b"video-redmi"}
        snapshots.update_devices.assert_called_with([])

        feed.close()
        video.close.assert_called_once()
        snapshots.close.assert_called_once()


def test_snapshot_fallback_is_cleared_for_a_new_usb_connection():
    device = usb_device("phone")
    with (
        patch("desktop.preview_feed.find_preview_server", return_value=Path("scrcpy-server")),
        patch("desktop.preview_feed.find_spec", return_value=object()),
        patch("desktop.preview_feed.VideoPreviewWorker") as video_factory,
        patch("desktop.preview_feed.USBPreviewWorker") as snapshot_factory,
    ):
        feed = PreviewFeed("adb", "scrcpy", "scrcpy 5.0.1")
        feed.update_devices([device])
        video_factory.return_value.drain.return_value = {"phone": None}
        snapshot_factory.return_value.drain.return_value = {}
        feed.drain()
        snapshot_factory.return_value.update_devices.assert_called_with([device])

        reconnected = replace(device, transport_id="2")
        assert feed.update_devices([reconnected]) == {"phone"}
        video_factory.return_value.update_devices.assert_called_with([reconnected])
        snapshot_factory.return_value.update_devices.assert_called_with([])

        assert feed.update_devices([]) == {"phone"}
        video_factory.return_value.update_devices.assert_called_with([])


def test_snapshot_fallback_runs_without_matching_scrcpy_server():
    device = usb_device("phone")
    with (
        patch("desktop.preview_feed.find_preview_server", return_value=None),
        patch("desktop.preview_feed.VideoPreviewWorker") as video_factory,
        patch("desktop.preview_feed.USBPreviewWorker") as snapshot_factory,
    ):
        feed = PreviewFeed("adb", None, None)
        feed.update_devices([device])
        video_factory.assert_not_called()
        snapshot_factory.return_value.update_devices.assert_called_once_with([device])


def test_feed_admits_twenty_devices_and_preserves_snapshot_fallback():
    devices = [
        replace(usb_device(f"phone-{i}"), transport_id=str(i))
        for i in range(1, 22)
    ]
    with (
        patch("desktop.preview_feed.find_preview_server", return_value=Path("scrcpy-server")),
        patch("desktop.preview_feed.find_spec", return_value=object()),
        patch("desktop.preview_feed.VideoPreviewWorker") as video_factory,
        patch("desktop.preview_feed.USBPreviewWorker") as snapshot_factory,
    ):
        feed = PreviewFeed("adb", "scrcpy", "scrcpy 5.0.1")
        feed.update_devices(devices)
        video = video_factory.return_value
        snapshots = snapshot_factory.return_value
        video.update_devices.assert_called_once_with(devices[:20])

        video.drain.return_value = {devices[19].serial: None}
        snapshots.drain.return_value = {}
        feed.drain()
        snapshots.update_devices.assert_called_with([devices[19]])


def test_native_window_frees_video_capture_for_that_phone():
    first = usb_device("realme")
    second = usb_device("redmi")
    with (
        patch("desktop.preview_feed.find_preview_server", return_value=Path("scrcpy-server")),
        patch("desktop.preview_feed.find_spec", return_value=object()),
        patch("desktop.preview_feed.VideoPreviewWorker") as video_factory,
        patch("desktop.preview_feed.USBPreviewWorker") as snapshot_factory,
    ):
        feed = PreviewFeed("adb", "scrcpy", "scrcpy 5.0.1")
        feed.update_devices([first, second])
        video = video_factory.return_value
        snapshots = snapshot_factory.return_value

        feed.set_scrcpy_windows({first.serial})
        video.update_devices.assert_called_with([second])
        snapshots.update_devices.assert_called_with([first])

        feed.set_scrcpy_windows(set())
        video.update_devices.assert_called_with([first, second])
        snapshots.update_devices.assert_called_with([])


def test_source_for_lifecycle_and_observable_fallback():
    phone1 = usb_device("p1")
    phone2 = usb_device("p2")
    with (
        patch("desktop.preview_feed.find_preview_server", return_value=Path("scrcpy-server")),
        patch("desktop.preview_feed.find_spec", return_value=object()),
        patch("desktop.preview_feed.VideoPreviewWorker") as video_factory,
        patch("desktop.preview_feed.USBPreviewWorker") as snapshot_factory,
    ):
        feed = PreviewFeed("adb", "scrcpy", "scrcpy 5.0.1")
        feed.update_devices([phone1, phone2])
        video = video_factory.return_value
        snapshots = snapshot_factory.return_value

        # До получения активных данных статус 'pending'
        assert feed.source_for("p1") == "pending"
        assert feed.source_for("p2") == "pending"
        assert feed.source_for("unknown") is None

        # После получения активного видеокадра статус 'video'
        video.drain.return_value = {"p1": b"vframe-p1"}
        snapshots.drain.return_value = {}
        frames = feed.drain()
        assert frames == {"p1": b"vframe-p1"}
        assert feed.source_for("p1") == "video"
        assert feed.source_for("p2") == "pending"

        # Статичный экран (нет новых кадров) сохраняет статус 'video'
        video.drain.return_value = {}
        snapshots.drain.return_value = {}
        assert feed.drain() == {}
        assert feed.source_for("p1") == "video"

        # Сбой видео на p1 переводит в fallback и делает это наблюдаемым
        assert feed.is_fallback("p1") is False
        video.drain.return_value = {"p1": None}
        snapshots.drain.return_value = {}
        feed.drain()
        assert feed.is_fallback("p1") is True
        assert "p1" in feed.fallback_serials
        # Пока снимок не пришел — статус 'pending'
        assert feed.source_for("p1") == "pending"

        # Приход снимка переводит статус в 'snapshot'
        snapshots.drain.return_value = {"p1": b"snap-p1"}
        video.drain.return_value = {}
        assert feed.drain() == {"p1": b"snap-p1"}
        assert feed.source_for("p1") == "snapshot"

        # Восстановление видеопотока возвращает статус 'video'
        video.drain.return_value = {"p1": b"vframe-p1-recovered"}
        snapshots.drain.return_value = {}
        assert feed.drain() == {"p1": b"vframe-p1-recovered"}
        assert feed.is_fallback("p1") is False
        assert feed.source_for("p1") == "video"

        # Открытие окна scrcpy переводит в snapshots
        feed.set_scrcpy_windows({"p1"})
        snapshots.drain.return_value = {"p1": b"snap-p1-scrcpy"}
        video.drain.return_value = {}
        assert feed.drain() == {"p1": b"snap-p1-scrcpy"}
        assert feed.source_for("p1") == "snapshot"

        # Ручной сброс / retry_video
        feed.retry_video()
        assert feed.fallback_serials == set()

        # Отключение устройства
        feed.update_devices([])
        assert feed.source_for("p1") is None


def test_drain_batch_video_and_snapshot_same_serial_prefers_video():
    phone = usb_device("p1")
    with (
        patch("desktop.preview_feed.find_preview_server", return_value=Path("scrcpy-server")),
        patch("desktop.preview_feed.find_spec", return_value=object()),
        patch("desktop.preview_feed.VideoPreviewWorker") as video_factory,
        patch("desktop.preview_feed.USBPreviewWorker") as snapshot_factory,
    ):
        feed = PreviewFeed("adb", "scrcpy", "scrcpy 5.0.1")
        feed.update_devices([phone])
        video = video_factory.return_value
        snapshots = snapshot_factory.return_value

        # Сначала устройство переходит в fallback
        video.drain.return_value = {"p1": None}
        snapshots.drain.return_value = {}
        feed.drain()
        assert feed.is_fallback("p1") is True

        # В одном батче приходят успешное видео и запоздалый снимок
        video.drain.return_value = {"p1": b"vframe-p1"}
        snapshots.drain.return_value = {"p1": b"snap-p1"}
        frames = feed.drain()

        # Возвращается видеокадр, источник помечен как video, а не snapshot
        assert frames == {"p1": b"vframe-p1"}
        assert feed.source_for("p1") == "video"
        assert feed.is_fallback("p1") is False


def test_drain_discards_queued_snapshot_in_wrong_source_or_window_phase():
    phone = usb_device("p1")
    with (
        patch("desktop.preview_feed.find_preview_server", return_value=Path("scrcpy-server")),
        patch("desktop.preview_feed.find_spec", return_value=object()),
        patch("desktop.preview_feed.VideoPreviewWorker") as video_factory,
        patch("desktop.preview_feed.USBPreviewWorker") as snapshot_factory,
    ):
        feed = PreviewFeed("adb", "scrcpy", "scrcpy 5.0.1")
        feed.update_devices([phone])
        video = video_factory.return_value
        snapshots = snapshot_factory.return_value

        # Устройство находится в нормальном режиме видео
        # Запоздалый снимок из очереди отбрасывается
        video.drain.return_value = {}
        snapshots.drain.return_value = {"p1": b"stale-snap"}
        assert feed.drain() == {}
        assert feed.source_for("p1") == "pending"

        # Получаем валидный видеокадр
        video.drain.return_value = {"p1": b"vframe-1"}
        snapshots.drain.return_value = {}
        assert feed.drain() == {"p1": b"vframe-1"}
        assert feed.source_for("p1") == "video"

        # Открываем окно scrcpy -> snapshots легитимны
        feed.set_scrcpy_windows({"p1"})
        snapshots.drain.return_value = {"p1": b"snap-window"}
        video.drain.return_value = {}
        assert feed.drain() == {"p1": b"snap-window"}
        assert feed.source_for("p1") == "snapshot"

        # Закрываем окно scrcpy -> устройство возвращается в фазу видео
        feed.set_scrcpy_windows(set())
        # Снимок, оставшийся в очереди от фазы окна, отбрасывается
        snapshots.drain.return_value = {"p1": b"stale-window-snap"}
        video.drain.return_value = {}
        assert feed.drain() == {}
        assert feed.source_for("p1") == "pending"


def test_drain_clears_source_on_returned_none_for_active_snapshot():
    phone = usb_device("p1")
    with (
        patch("desktop.preview_feed.find_preview_server", return_value=None),
        patch("desktop.preview_feed.USBPreviewWorker") as snapshot_factory,
    ):
        feed = PreviewFeed("adb", None, None)
        feed.update_devices([phone])
        snapshots = snapshot_factory.return_value

        # Успешный снимок переводит в статус snapshot
        snapshots.drain.return_value = {"p1": b"snap-1"}
        assert feed.drain() == {"p1": b"snap-1"}
        assert feed.source_for("p1") == "snapshot"

        # Неуспешный снимок (None) сбрасывает активный статус snapshot в pending
        snapshots.drain.return_value = {"p1": None}
        assert feed.drain() == {"p1": None}
        assert feed.source_for("p1") == "pending"
