"""Контроллер настольного приложения DroidHub: координация ADB, scrcpy и фоновых задач."""

from __future__ import annotations

import logging
import queue
import re
import threading
from typing import Callable

from desktop.adb_client import AdbClient, AdbClientError, DeviceInfo
from desktop.adb_server_instance import local_adb_server_instance
from desktop.binaries import BinaryInfo, find_adb, find_scrcpy, get_installation_guide
from desktop.hub_client import HubClient, HubClientError, HubDevice
from desktop.link_service import is_valid_usb_device
from desktop.scrcpy_launch_queue import ScrcpyLaunchQueue
from desktop.scrcpy_manager import ScrcpyManager


logger = logging.getLogger(__name__)


class AppController:
    """Главный контроллер логики настольного контроллера DroidHub.

    Обеспечивает:
    - Неблокирующее фоновое обновление списка устройств
    - Защиту от автоматического запуска сетевых ADB-устройств
    - Проверку готовности устройства перед запуском scrcpy
    - Синхронизацию статусов и корректное завершение
    """

    def __init__(
        self,
        custom_adb_path: str | None = None,
        custom_scrcpy_path: str | None = None,
    ) -> None:
        self.adb_info: BinaryInfo = find_adb(custom_adb_path)
        self.scrcpy_info: BinaryInfo = find_scrcpy(custom_scrcpy_path)

        adb_bin = self.adb_info.path if self.adb_info.found else "adb"
        scrcpy_bin = self.scrcpy_info.path if self.scrcpy_info.found else "scrcpy"

        self.adb_client = AdbClient(adb_bin)
        self.scrcpy_manager = ScrcpyManager(scrcpy_bin, adb_bin)
        self.launch_queue = ScrcpyLaunchQueue(
            manager=self.scrcpy_manager,
            get_device_fn=self.get_device,
            validate_target_fn=self._check_scrcpy_usb_target,
        )

        self._devices: list[DeviceInfo] = []
        self._devices_lock = threading.Lock()
        self._is_refreshing = False
        self._refresh_lock = threading.Lock()

        # Состояние удалённого сервера DroidHub
        self._hub_devices: list[HubDevice] = []
        self._hub_devices_lock = threading.Lock()
        self._is_hub_refreshing = False
        self._hub_refresh_lock = threading.Lock()
        self._hub_request_id = 0
        self._hub_closed = False

    @property
    def devices(self) -> list[DeviceInfo]:
        """Возвращает текущую копию списка обнаруженных устройств."""
        with self._devices_lock:
            return list(self._devices)

    def get_device(self, serial: str) -> DeviceInfo | None:
        """Находит устройство по серийному номеру."""
        with self._devices_lock:
            for dev in self._devices:
                if dev.serial == serial:
                    return dev
        return None

    def _check_scrcpy_usb_target(self, serial: str, expected_transport: str | None) -> str | None:
        """Проверяет выбранное USB-подключение по свежему списку перед запуском scrcpy."""
        if not re.fullmatch(r"[1-9][0-9]*", expected_transport or ""):
            return "USB-подключение не подтверждено. Обновите «Парк» и выберите телефон заново."

        try:
            devices = self.adb_client.list_devices()
        except (AdbClientError, OSError):
            return "Не удалось получить свежий список ADB. Проверьте подключение ADB."

        matches = [device for device in devices if device.serial == serial]
        if not matches:
            return "Телефон отключён. Проверьте USB-кабель и выберите телефон заново."
        if len(matches) != 1:
            return "ADB обнаружил несколько подключений с одним серийным номером. Проверьте подключения."

        device = matches[0]
        if device.state == "unauthorized" and device.usb_info and not device.is_network:
            return "Разрешите отладку по USB на телефоне и повторите запуск."
        if device.state == "offline":
            return "Телефон не отвечает по ADB. Проверьте USB-кабель или переподключите телефон."
        if serial.startswith("emulator-") or not is_valid_usb_device(device):
            return "Телефон не готов к управлению по USB. Проверьте подключение и статус в «Парке»."
        if device.transport_id != expected_transport:
            return "USB-подключение изменилось. Обновите «Парк» и выберите телефон заново."
        return None

    def refresh_binaries(
        self,
        custom_adb: str | None = None,
        custom_scrcpy: str | None = None,
    ) -> None:
        """Повторно ищет исполняемые файлы adb и scrcpy."""
        self.adb_info = find_adb(custom_adb)
        self.scrcpy_info = find_scrcpy(custom_scrcpy)

        if self.adb_info.found and self.adb_info.path:
            self.adb_client.adb_path = self.adb_info.path
            self.scrcpy_manager.adb_path = self.adb_info.path
        if self.scrcpy_info.found and self.scrcpy_info.path:
            self.scrcpy_manager.set_scrcpy_path(self.scrcpy_info.path)

    def refresh_devices_sync(self) -> tuple[list[DeviceInfo], str | None]:
        """Синхронно обновляет список устройств.

        Возвращает: (список_устройств, сообщение_об_ошибке | None)
        """
        # Сначала проверяем наличие ADB
        if not self.adb_info.found:
            self._invalidate_device_snapshot()
            return [], "Утилита ADB не найдена. Проверьте установку или укажите путь."

        try:
            before = local_adb_server_instance()
            new_devices = self.adb_client.list_devices()
            after = local_adb_server_instance() if new_devices else None
            if new_devices and before != after:
                if after is None:
                    raise AdbClientError("Не удалось подтвердить экземпляр сервера ADB после обновления.")
                # Listing may have started ADB. Read the inventory again against the new listener.
                new_devices = self.adb_client.list_devices()
                if local_adb_server_instance() != after:
                    raise AdbClientError("Сервер ADB изменился во время обновления списка телефонов.")
            for device in new_devices:
                device.adb_server_instance = after
            current_serials = {dev.serial for dev in new_devices}

            # Обрабатываем физически отключенные устройства
            self.scrcpy_manager.handle_device_disconnection(current_serials)
            if hasattr(self, "launch_queue") and self.launch_queue is not None:
                queued = self.launch_queue.get_queued_serials()
                disc = [s for s in queued if s not in current_serials]
                if disc:
                    self.launch_queue.cancel(disc)
            # Обновляем состояния завершившихся процессов
            self.scrcpy_manager.poll_sessions()

            with self._devices_lock:
                self._devices = new_devices

            return new_devices, None
        except AdbClientError as err:
            self._invalidate_device_snapshot()
            logger.warning("Ошибка при получении списка устройств: %s", err)
            return [], str(err)
        except Exception as exc:
            self._invalidate_device_snapshot()
            logger.exception("Непредвиденная ошибка при обновлении устройств")
            return [], f"Ошибка обновления: {exc}"

    def _invalidate_device_snapshot(self) -> None:
        with self._devices_lock:
            self._devices = []
        if self.launch_queue is not None:
            self.launch_queue.cancel(self.launch_queue.get_queued_serials())

    def refresh_devices_async(
        self,
        on_success: Callable[[list[DeviceInfo]], None] | None = None,
        on_error: Callable[[str], None] | None = None,
    ) -> bool:
        """Запускает неблокирующее обновление устройств в фоновом потоке.

        Возвращает True, если поток запущен, или False, если обновление уже выполняется.
        """
        with self._refresh_lock:
            if self._is_refreshing:
                return False
            self._is_refreshing = True

        def _worker() -> None:
            try:
                devices, err = self.refresh_devices_sync()
                if err:
                    if on_error:
                        on_error(err)
                else:
                    if on_success:
                        on_success(devices)
            finally:
                with self._refresh_lock:
                    self._is_refreshing = False

        thread = threading.Thread(target=_worker, name="AdbRefreshWorker", daemon=True)
        thread.start()
        return True

    def start_device_scrcpy(self, serial: str) -> tuple[bool, str]:
        """Запускает окно scrcpy для указанного устройства с проверками готовности."""
        if not self.scrcpy_info.found:
            return False, (
                "Утилита scrcpy не найдена на компьютере. "
                "Установите scrcpy (см. раздел 'Справка')."
            )

        dev = self.get_device(serial)
        if not dev:
            return False, f"Устройство '{serial}' не найдено среди подключенных."

        if dev.is_network:
            return False, f"Пропуск {dev.display_name}: сетевые ADB-устройства не открываются автоматически."

        if not dev.is_ready:
            if dev.state.lower() == "unauthorized":
                return False, (
                    f"Устройство {dev.display_name} не авторизовано!\n"
                    "Разблокируйте экран телефона и подтвердите запрос "
                    "«Разрешить отладку по USB с этого компьютера»."
                )
            if dev.state.lower() == "offline":
                return False, (
                    f"Устройство {dev.display_name} находится в офлайне.\n"
                    "Проверьте USB-кабель или переподключите устройство."
                )
            return False, (
                f"Невозможно запустить scrcpy: устройство в состоянии '{dev.state_display}'."
            )

        scope = {}
        if dev.transport_id and dev.adb_server_instance:
            scope["expected_usb"] = (dev.transport_id, dev.adb_server_instance)
        ok, err = self.scrcpy_manager.start(serial, title=dev.model_display, **scope)
        if ok:
            return True, f"Окно scrcpy успешно открыто для {dev.display_name}."
        return False, err or "Неизвестная ошибка при запуске scrcpy."

    def stop_device_scrcpy(self, serial: str) -> tuple[bool, str]:
        """Закрывает окно scrcpy для указанного устройства."""
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            self.launch_queue.cancel(serial)
        ok, err = self.scrcpy_manager.stop(serial)
        if ok:
            return True, f"Окно scrcpy для '{serial}' закрыто."
        return False, err or "Не удалось закрыть окно scrcpy."

    def start_selected_usb_devices(self, serials: list[str]) -> tuple[int, list[str]]:
        """Запускает scrcpy для выбранных USB-устройств.

        Строгое правило: сетевые ADB-устройства никогда не открываются автоматически!
        Возвращает: (количество_успешно_запущенных, список_сообщений_и_предупреждений)
        """
        messages: list[str] = []
        started_count = 0

        if not serials:
            messages.append("Не выбрано ни одного устройства.")
            return 0, messages

        for serial in serials:
            dev = self.get_device(serial)
            if not dev:
                messages.append(f"Устройство '{serial}' не найдено.")
                continue

            # Защита: сетевые ADB-устройства не открывать автоматически!
            if dev.is_network:
                messages.append(
                    f"Пропуск {dev.display_name}: сетевые ADB-устройства не открываются автоматически."
                )
                continue

            # Проверка готовности
            if not dev.is_ready:
                messages.append(
                    f"Пропуск {dev.display_name}: статус '{dev.state_display}' (не готов)."
                )
                continue

            # Пропуск уже запущенных
            if self.scrcpy_manager.is_running(serial):
                messages.append(f"{dev.display_name}: окно scrcpy уже запущено.")
                continue

            ok, err = self.start_device_scrcpy(serial)
            if ok:
                started_count += 1
                messages.append(f"Запущено окно для {dev.display_name}.")
            else:
                messages.append(f"Ошибка для {dev.display_name}: {err}")

        return started_count, messages

    def stop_all_scrcpy(self) -> int:
        """Останавливает все запущенные окна scrcpy."""
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            queued = self.launch_queue.get_queued_serials()
            if queued:
                self.launch_queue.cancel(queued)
        return self.scrcpy_manager.stop_all()

    def enqueue_device_scrcpy(self, serial: str, title: str | None = None) -> bool:
        """Ставит запуск scrcpy для устройства в фоновую очередь."""
        if not hasattr(self, "launch_queue") or self.launch_queue is None:
            ok, _ = self.start_device_scrcpy(serial)
            return ok
        accepted = self.launch_queue.enqueue([serial], titles={serial: title} if title else None)
        return len(accepted) > 0

    def enqueue_selected_usb_devices(
        self,
        serials: list[str],
        titles: dict[str, str] | None = None,
    ) -> list[str]:
        """Ставит запуск выбранных устройств в фоновую очередь."""
        if not hasattr(self, "launch_queue") or self.launch_queue is None:
            started, _ = self.start_selected_usb_devices(serials)
            return serials[:started]
        return self.launch_queue.enqueue(serials, titles=titles)

    def cancel_scrcpy_launch(self, serials: list[str] | str) -> list[str]:
        """Отменяет ожидающий или in-flight запуск устройств."""
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            return self.launch_queue.cancel(serials)
        return []

    def retry_failed_scrcpy(self, serials: list[str] | None = None) -> list[str]:
        """Повторяет запуск устройств, завершившихся ошибкой."""
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            return self.launch_queue.retry_failed(serials)
        return []

    def get_instructions(self) -> str:
        """Возвращает справочный текст с инструкциями."""
        return get_installation_guide()

    @property
    def hub_devices(self) -> list[HubDevice]:
        """Возвращает текущую копию списка устройств удалённого сервера DroidHub."""
        with self._hub_devices_lock:
            return list(self._hub_devices)

    def get_hub_device(self, device_id: str) -> HubDevice | None:
        """Находит устройство удалённого сервера по его ID."""
        with self._hub_devices_lock:
            for dev in self._hub_devices:
                if dev.id == device_id:
                    return dev
        return None

    @staticmethod
    def _sanitize_token(message: str, token: str) -> str:
        """Маскирует секретный токен в строке сообщения об ошибке."""
        if not message:
            return ""
        if token:
            clean = token.strip()
            if clean and clean in message:
                message = message.replace(clean, "***")
            if token in message:
                message = message.replace(token, "***")
        return message

    def _fetch_hub_devices_network(
        self,
        base_url: str,
        token: str,
        timeout: float = 5.0,
        *,
        inventory: Callable[[], list[HubDevice]] | None = None,
    ) -> tuple[list[HubDevice], HubClientError | None]:
        """Выполняет сетевой запрос к серверу без изменения внутреннего состояния контроллера."""
        clean_url = (base_url or "").strip()
        clean_token = (token or "").strip()

        if not clean_url:
            return [], HubClientError("Укажите URL сервера DroidHub (HTTPS).")
        if not clean_token and inventory is None:
            return [], HubClientError("Укажите токен авторизации (Bearer token).")

        try:
            if inventory is not None:
                return inventory(), None
            client = HubClient(base_url=clean_url, token=clean_token, timeout=timeout)
            devices = client.list_devices()
            return devices, None
        except HubClientError as err:
            err_msg = self._sanitize_token(str(err), clean_token)
            return [], HubClientError(err_msg, retryable=err.retryable)
        except Exception:
            return [], HubClientError("Непредвиденная ошибка подключения к серверу DroidHub.")

    def _begin_hub_request(self) -> int | None:
        with self._hub_refresh_lock:
            if self._hub_closed or self._is_hub_refreshing:
                return None
            self._hub_request_id += 1
            self._is_hub_refreshing = True
            return self._hub_request_id

    def invalidate_hub_request(self, *, clear_devices: bool = False) -> None:
        """Отбрасывает результат, оставляя занятым слот до завершения запроса."""
        with self._hub_refresh_lock:
            self._hub_request_id += 1
            if clear_devices:
                with self._hub_devices_lock:
                    self._hub_devices.clear()

    def fetch_hub_devices_sync(
        self,
        base_url: str,
        token: str,
        timeout: float = 5.0,
    ) -> tuple[list[HubDevice], str | None]:
        """Синхронно запрашивает список устройств с удалённого сервера DroidHub.

        Возвращает: (список_устройств_хаба, сообщение_об_ошибке | None)
        Контроллер использует токен только для сетевого запроса.
        """
        generation = self._begin_hub_request()
        if generation is None:
            return [], "Запрос к серверу сейчас недоступен."
        try:
            devices, err = self._fetch_hub_devices_network(base_url, token, timeout=timeout)
            with self._hub_refresh_lock:
                if generation != self._hub_request_id:
                    return [], "Запрос к серверу отменён."
                if err is None:
                    with self._hub_devices_lock:
                        self._hub_devices = list(devices)
            return devices, str(err) if err else None
        finally:
            with self._hub_refresh_lock:
                self._is_hub_refreshing = False

    def fetch_hub_devices_async(
        self,
        base_url: str,
        token: str,
        timeout: float = 5.0,
        result_queue: queue.Queue | None = None,
        on_success: Callable[..., None] | None = None,
        on_error: Callable[..., None] | None = None,
        request_id: int | None = None,
        *,
        inventory: Callable[[], list[HubDevice]] | None = None,
    ) -> int | None:
        """Запускает неблокирующий фоновый запрос устройств к удалённому серверу DroidHub.

        Результат помещается в result_queue как (request_id, devices, HubClientError | None)
        и/или передаётся в коллбэки on_success/on_error.
        Возвращает идентификатор запроса или None, если слот занят или контроллер закрыт.
        """
        generation = self._begin_hub_request()
        if generation is None:
            return None
        rid = generation if request_id is None else request_id

        def _worker() -> None:
            try:
                if inventory is None:
                    devices, err = self._fetch_hub_devices_network(base_url, token, timeout=timeout)
                else:
                    devices, err = self._fetch_hub_devices_network(base_url, "", inventory=inventory)
                with self._hub_refresh_lock:
                    if generation != self._hub_request_id:
                        return
                    if err is None:
                        with self._hub_devices_lock:
                            self._hub_devices = list(devices)
                    if result_queue is not None:
                        result_queue.put((rid, devices, err))
            finally:
                with self._hub_refresh_lock:
                    self._is_hub_refreshing = False

            callback = on_error if err else on_success
            if callback is not None:
                result = str(err) if err else devices
                try:
                    callback(result, rid)
                except TypeError:
                    callback(result)

        thread = threading.Thread(
            target=_worker,
            name=f"HubRefreshWorker-{rid}",
            daemon=True,
        )
        try:
            thread.start()
        except RuntimeError:
            with self._hub_refresh_lock:
                self._is_hub_refreshing = False
            raise
        return rid

    def shutdown(self) -> None:
        """Корректно останавливает все процессы и фоновые задачи при закрытии приложения."""
        with self._hub_refresh_lock:
            self._hub_closed = True
            self._hub_request_id += 1
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            self.launch_queue.stop()
        self.stop_all_scrcpy()
