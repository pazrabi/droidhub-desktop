"""Очередь фонового запуска процессов scrcpy (FIFO).

Обеспечивает:
- Последовательный неблокирующий запуск окон scrcpy одним фоновым воркером
- Дедупликацию устройств в очереди и среди активных окон
- Исключение сетевых ADB-устройств
- Учет передачи видеопотока предварительного просмотра (handoff)
- Корректную отмену ожидающих и in-flight запусков без утечки окон
- Предоставление обратной связи о статусе и ошибках по каждому устройству
- Возможность повтора для устройств с ошибкой запуска
- Полную изоляцию от Tk в потоке воркера
"""

from __future__ import annotations

from dataclasses import dataclass, field
import logging
import threading
import time
from typing import Callable, Sequence

from desktop.adb_client import DeviceInfo, is_network_serial
from desktop.scrcpy_manager import ScrcpyManager


logger = logging.getLogger(__name__)


@dataclass
class LaunchItem:
    """Элемент очереди запуска scrcpy."""
    serial: str
    title: str | None = None
    state: str = "queued"  # "queued", "launching", "success", "failed", "cancelled"
    error: str | None = None
    created_at: float = field(default_factory=time.time)
    updated_at: float = field(default_factory=time.time)
    extra_args: tuple[str, ...] = ()
    expected_transport: str | None = None


class ScrcpyLaunchQueue:
    """FIFO очередь фонового запуска scrcpy."""

    def __init__(
        self,
        manager: ScrcpyManager,
        get_device_fn: Callable[[str], DeviceInfo | None] | None = None,
        is_video_active_fn: Callable[[str], bool] | None = None,
        get_title_fn: Callable[[str], str | None] | None = None,
        on_status_change: Callable[[str, str, str | None], None] | None = None,
        *,
        validate_target_fn: Callable[[str, str | None], str | None] | None = None,
        is_inspector_active_fn: Callable[[str], bool] | None = None,
        handoff_timeout_s: float = 5.0,
    ) -> None:
        self.manager = manager
        self.get_device_fn = get_device_fn
        self.is_video_active_fn = is_video_active_fn
        self.get_title_fn = get_title_fn
        self.on_status_change = on_status_change
        self.validate_target_fn = validate_target_fn
        self.is_inspector_active_fn = is_inspector_active_fn
        self.handoff_timeout_s = handoff_timeout_s

        self._lock = threading.RLock()
        self._cv = threading.Condition(self._lock)
        self._items: dict[str, LaunchItem] = {}
        self._queue: list[str] = []
        self._current_serial: str | None = None
        self._running = True

        self._worker_thread = threading.Thread(
            target=self._run_worker,
            name="ScrcpyLaunchQueueWorker",
            daemon=True,
        )
        self._worker_thread.start()

    def enqueue(
        self,
        serials: Sequence[str] | str,
        titles: dict[str, str] | None = None,
        *,
        extra_args: Sequence[str] = (),
    ) -> list[str]:
        """Добавляет устройства в очередь запуска (FIFO).

        Исключает сетевые устройства, дедуплицирует уже находящиеся в очереди или активные.
        Возвращает список фактически принятых в очередь серийных номеров.

        Дополнительные аргументы сохраняются для каждой цели, включая повторный запуск.
        """
        if isinstance(serials, str):
            serials = [serials]

        accepted: list[str] = []
        options = tuple(extra_args)
        with self._cv:
            if not self._running:
                return []

            for serial in serials:
                if not serial:
                    continue

                # Исключаем сетевые устройства
                if is_network_serial(serial):
                    logger.info("Пропуск %s: сетевое ADB-устройство", serial)
                    continue
                dev = self.get_device_fn(serial) if self.get_device_fn else None
                if dev and dev.is_network:
                    logger.info("Пропуск %s: сетевое ADB-устройство", serial)
                    continue

                # Дедупликация: уже в очереди или сейчас запускается
                if serial in self._queue or serial == self._current_serial:
                    continue
                existing_item = self._items.get(serial)
                if existing_item and existing_item.state in ("queued", "launching"):
                    continue

                # Дедупликация: уже активно запущено в scrcpy_manager
                if self.manager.is_running(serial):
                    continue

                # Исключаем устройства, открытые во встроенном инспекторе
                if self.is_inspector_active_fn and self.is_inspector_active_fn(serial):
                    logger.info("Пропуск %s: устройство открыто во встроенном инспекторе", serial)
                    continue

                title = None
                if titles and serial in titles:
                    title = titles[serial]
                elif self.get_title_fn:
                    title = self.get_title_fn(serial)

                item = LaunchItem(
                    serial=serial,
                    title=title,
                    extra_args=options,
                    expected_transport=dev.transport_id if dev is not None else None,
                )
                self._items[serial] = item
                self._queue.append(serial)
                accepted.append(serial)

            if accepted:
                self._cv.notify_all()

        return accepted

    def cancel(self, serials: Sequence[str] | str) -> list[str]:
        """Отменяет запуск для указанных устройств.

        Если устройство в очереди — удаляет его.
        Если устройство в процессе запуска (in-flight) — отменяет его в менеджере.
        """
        if isinstance(serials, str):
            serials = [serials]

        targets = set(serials)
        cancelled: list[str] = []
        to_stop_in_manager: list[str] = []

        with self._cv:
            for serial in targets:
                if serial in self._queue:
                    self._queue.remove(serial)
                    item = self._items.get(serial)
                    if item:
                        item.state = "cancelled"
                        item.updated_at = time.time()
                    cancelled.append(serial)
                elif serial == self._current_serial:
                    item = self._items.get(serial)
                    if item:
                        item.state = "cancelled"
                        item.updated_at = time.time()
                    cancelled.append(serial)
                    to_stop_in_manager.append(serial)

        # Остановка in-flight вне блокировки
        for serial in to_stop_in_manager:
            self.manager.stop(serial)

        return cancelled

    def get_queued_serials(self) -> list[str]:
        """Возвращает список устройств в очереди и запускаемых в данный момент."""
        with self._lock:
            result: list[str] = []
            if self._current_serial:
                result.append(self._current_serial)
            result.extend(self._queue)
            return result

    def is_queued_or_launching(self, serial: str) -> bool:
        """Проверяет, находится ли устройство в очереди или в процессе старта."""
        with self._lock:
            return serial == self._current_serial or serial in self._queue

    def get_feedback(self, serial: str) -> LaunchItem | None:
        """Возвращает информацию о последнем статусе устройства."""
        with self._lock:
            return self._items.get(serial)

    def get_all_feedback(self) -> dict[str, LaunchItem]:
        """Возвращает копию всех статусов устройств."""
        with self._lock:
            return dict(self._items)

    def get_failed_serials(self) -> list[str]:
        """Возвращает список устройств, запуск которых завершился с ошибкой."""
        with self._lock:
            return [s for s, it in self._items.items() if it.state == "failed"]

    def retry_failed(self, serials: Sequence[str] | str | None = None) -> list[str]:
        """Повторяет запуск устройств, завершившихся ошибкой."""
        with self._lock:
            if serials is None:
                to_retry = [s for s, it in self._items.items() if it.state == "failed"]
            else:
                if isinstance(serials, str):
                    serials = [serials]
                to_retry = [
                    s for s in serials
                    if s in self._items and self._items[s].state == "failed"
                ]
            items = [self._items.pop(s) for s in dict.fromkeys(to_retry)]
            accepted: list[str] = []
            for item in items:
                titles = {item.serial: item.title} if item.extra_args and item.title else None
                queued = self.enqueue(item.serial, titles=titles, extra_args=item.extra_args)
                if queued:
                    # Воркер получит запись с исходным ID после освобождения блокировки.
                    self._items[item.serial].expected_transport = item.expected_transport
                    accepted.extend(queued)
            return accepted

    def clear_feedback(self, serial: str | None = None) -> None:
        """Очищает статус для указанного устройства или всех завершенных."""
        with self._lock:
            if serial is not None:
                if serial not in self._queue and serial != self._current_serial:
                    self._items.pop(serial, None)
            else:
                to_remove = [
                    s for s, it in self._items.items()
                    if it.state in ("success", "failed", "cancelled")
                    and s not in self._queue and s != self._current_serial
                ]
                for s in to_remove:
                    self._items.pop(s, None)

    def stop(self) -> None:
        """Останавливает воркер и отменяет все ожидающие и in-flight задачи."""
        with self._cv:
            self._running = False
            for s in self._queue:
                item = self._items.get(s)
                if item:
                    item.state = "cancelled"
                    item.updated_at = time.time()
            self._queue.clear()

            current = self._current_serial
            if current:
                item = self._items.get(current)
                if item:
                    item.state = "cancelled"
                    item.updated_at = time.time()
            self._cv.notify_all()

        if current:
            self.manager.stop(current)

        if self._worker_thread.is_alive() and threading.current_thread() != self._worker_thread:
            self._worker_thread.join(timeout=1.0)

    def _finish_launch(self, serial: str, success: bool, error: str | None) -> None:
        state = "success" if success else "failed"
        with self._cv:
            if self._current_serial == serial:
                self._current_serial = None
            item = self._items.get(serial)
            if item:
                if item.state != "cancelled":
                    item.state = state
                    item.error = error
                item.updated_at = time.time()
                final_state = item.state
                final_err = item.error
            else:
                final_state = state
                final_err = error
            self._cv.notify_all()

        if self.on_status_change:
            try:
                self.on_status_change(serial, final_state, final_err)
            except Exception:
                pass

    def _run_worker(self) -> None:
        """Основной цикл фонового потока воркера (без Tk)."""
        while True:
            with self._cv:
                while self._running and not self._queue:
                    self._cv.wait(timeout=0.2)

                if not self._running:
                    break

                serial = self._queue.pop(0)
                self._current_serial = serial
                item = self._items.get(serial)
                if not item or item.state == "cancelled":
                    self._current_serial = None
                    continue

                item.state = "launching"
                item.updated_at = time.time()
                title = item.title
                options = item.extra_args

            try:
                # 1. Ревалидация устройства
                if self.get_device_fn:
                    dev = self.get_device_fn(serial)
                    if not dev:
                        self._finish_launch(serial, False, f"Устройство '{serial}' не найдено.")
                        continue
                    if dev.is_network:
                        self._finish_launch(
                            serial,
                            False,
                            f"Пропуск {dev.display_name}: сетевые ADB-устройства не открываются автоматически.",
                        )
                        continue
                    if not dev.is_ready:
                        if dev.state.lower() == "unauthorized":
                            msg = f"Устройство {dev.display_name} не авторизовано."
                        elif dev.state.lower() == "offline":
                            msg = f"Устройство {dev.display_name} в офлайне."
                        else:
                            msg = f"Устройство {dev.display_name} не готово ({dev.state_display})."
                        self._finish_launch(serial, False, msg)
                        continue

                    if not title:
                        if self.get_title_fn:
                            title = self.get_title_fn(serial)
                        if not title:
                            title = dev.model_display

                # 2. Ожидание завершения потока предварительного просмотра (handoff)
                if self.is_video_active_fn:
                    wait_start = time.monotonic()
                    while self._running and self.is_video_active_fn(serial):
                        with self._lock:
                            if not self._running or (
                                self._items.get(serial)
                                and self._items[serial].state == "cancelled"
                            ):
                                break
                        if time.monotonic() - wait_start > self.handoff_timeout_s:
                            break
                        time.sleep(0.05)

                with self._lock:
                    if not self._running or (
                        self._items.get(serial) and self._items[serial].state == "cancelled"
                    ):
                        self._finish_launch(serial, False, "Запуск отменен.")
                        continue

                if self.is_video_active_fn and self.is_video_active_fn(serial):
                    self._finish_launch(
                        serial,
                        False,
                        f"Предпросмотр всё ещё удерживает видеопоток устройства {serial}.",
                    )
                    continue

                if self.is_inspector_active_fn and self.is_inspector_active_fn(serial):
                    self._finish_launch(
                        serial,
                        False,
                        f"Устройство {serial} открыто во встроенном инспекторе.",
                    )
                    continue

                # Ревалидация устройства после ожидания handoff
                if self.get_device_fn:
                    dev = self.get_device_fn(serial)
                    if not dev:
                        self._finish_launch(serial, False, f"Устройство '{serial}' не найдено.")
                        continue
                    if dev.is_network or not dev.is_ready:
                        self._finish_launch(serial, False, f"Устройство {dev.display_name} не готово.")
                        continue

                # 3. Проверка: возможно уже запущено
                if self.manager.is_running(serial):
                    self._finish_launch(serial, True, None)
                    continue

                if self.validate_target_fn is not None:
                    error = self.validate_target_fn(serial, item.expected_transport)
                    with self._lock:
                        cancelled = not self._running or item.state == "cancelled"
                    if cancelled:
                        self._finish_launch(serial, False, "Запуск отменён.")
                        continue
                    if error is not None:
                        self._finish_launch(serial, False, error)
                        continue

                # 4. Запуск через ScrcpyManager
                if options:
                    ok, err = self.manager.start(serial, title=title, extra_args=list(options))
                else:
                    ok, err = self.manager.start(serial, title=title)

                with self._lock:
                    is_cancelled = not self._running or (
                        self._items.get(serial) and self._items[serial].state == "cancelled"
                    )

                if is_cancelled:
                    if ok or self.manager.is_running(serial):
                        try:
                            self.manager.stop(serial)
                        except Exception as exc:
                            logger.warning("Ошибка при остановке отмененного scrcpy для %s: %s", serial, exc)
                    self._finish_launch(serial, False, "Запуск отменен.")
                    continue

                if ok and self.get_device_fn:
                    dev = self.get_device_fn(serial)
                    if not dev or not dev.is_ready or dev.is_network:
                        try:
                            self.manager.stop(serial)
                        except Exception:
                            pass
                        self._finish_launch(
                            serial,
                            False,
                            f"Устройство '{serial}' отключено или не готово.",
                        )
                        continue

                self._finish_launch(serial, ok, err)

            except Exception as exc:
                logger.exception("Ошибка при обработке запуска scrcpy для %s: %s", serial, exc)
                self._finish_launch(serial, False, str(exc))
