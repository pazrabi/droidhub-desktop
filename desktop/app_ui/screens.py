"""Предпросмотр, встроенный инспектор и отдельные окна scrcpy."""

from __future__ import annotations

import time
from collections import Counter
from collections.abc import Callable, Iterable
from tkinter import messagebox, ttk

from desktop.adb_client import (
    DeviceInfo,
    has_transport_conflict,
    is_network_serial,
    positive_transport_id,
)
from desktop.device_inspector import DeviceInspectorPanel, InspectorUSBConnection
from desktop.link_service import is_valid_usb_device
from desktop.preview_feed import PreviewFeed
from desktop.scenario_scope import is_transport_id
from desktop.scrcpy_launch_queue import ScrcpyLaunchQueue
from desktop.usb_preview import USBConnectionKey, _device_connection_key


class ScreenSection:
    """Предпросмотр, встроенный инспектор и отдельные окна scrcpy."""

    def _init_screens(self) -> None:
        self._preview_worker: PreviewFeed | None = None
        self._preview_paths: tuple[str, str | None, str | None] | None = None
        self._pending_scrcpy: list[str] = []
        self.launch_queue: ScrcpyLaunchQueue | None = getattr(self.controller, "launch_queue", None)
        if self.launch_queue is None:
            mgr = getattr(self.controller, "scrcpy_manager", None)
            if mgr is not None:
                self.launch_queue = ScrcpyLaunchQueue(
                    manager=mgr,
                    get_device_fn=getattr(self.controller, "get_device", None),
                )
        self._inspector_handoff: frozenset[str] = frozenset()
        if self.launch_queue is not None:
            self.launch_queue.is_video_active_fn = self._is_video_active_for_serial
            self.launch_queue.get_title_fn = self._get_device_title
            self.launch_queue.is_inspector_active_fn = self._is_inspector_active_for_serial
        self._last_target_signature: tuple[tuple[USBConnectionKey, str | None], ...] | None = None
        self._preview_connection_keys: dict[str, USBConnectionKey] = {}
        self._preview_sources: dict[str, str | None] = {}

    def _create_inspector_widgets(self) -> None:
        self.inspector_panel = DeviceInspectorPanel(
            self.notebook,
            adb_client=getattr(self.controller, "adb_client", None),
            scrcpy_manager=getattr(self.controller, "scrcpy_manager", None),
            on_back=self._close_inspector,
        )
        self.notebook.add(self.inspector_panel, text="Экран телефона")

    def _clear_preview_source(self, serial: str) -> None:
        if callable(getattr(self.preview_grid, "set_preview_source", None)):
            self.preview_grid.set_preview_source(serial, None)
        if hasattr(self, "_preview_sources"):
            self._preview_sources.pop(serial, None)

    def _preview_usb_devices(self) -> dict[str, DeviceInfo]:
        devices = self._link_usb_devices
        serial_counts = Counter(device.serial for device in devices)
        transports = [positive_transport_id(device) for device in devices]
        transport_counts = Counter(transport for transport in transports if transport is not None)
        return {
            device.serial: device
            for device, transport in zip(devices, transports)
            if serial_counts[device.serial] == 1
            and (transport is None or transport_counts[transport] == 1)
            and is_valid_usb_device(device)
        }

    def _recheck_preview_connections(self, usb_by_serial: dict[str, DeviceInfo]) -> None:
        for serial, previous_key in list(self._preview_connection_keys.items()):
            device = usb_by_serial.get(serial)
            if device is None or _device_connection_key(device) != previous_key:
                self.preview_grid.set_preview(serial, None)
                self._clear_preview_source(serial)
                self._preview_connection_keys.pop(serial)

    def _sync_preview_devices(self) -> None:
        if self._is_closing:
            return
        usb_by_serial = self._preview_usb_devices()
        self._recheck_preview_connections(usb_by_serial)
        if self.notebook.select() != str(self.preview_grid):
            if self._preview_worker is not None:
                for serial in self._preview_worker.update_devices([]):
                    self._clear_preview_source(serial)
            self._last_target_signature = None
            return

        adb = self.controller.adb_info
        scrcpy = self.controller.scrcpy_info
        paths = (
            (adb.path, scrcpy.path, scrcpy.version)
            if adb.found and adb.path else None
        )
        if self._preview_paths != paths:
            self._stop_preview_worker()
            for device in self._link_usb_devices:
                self.preview_grid.set_preview(device.serial, None)
                self._clear_preview_source(device.serial)
            if hasattr(self, "_preview_sources"):
                self._preview_sources.clear()
            self._preview_connection_keys.clear()
            if paths:
                self._preview_worker = PreviewFeed(*paths)
                self._preview_paths = paths
            self._last_target_signature = None
        self._sync_preview_scrcpy_windows()

        self._sync_preview_targets(usb_by_serial)

    def _sync_preview_targets(self, usb_by_serial: dict[str, DeviceInfo]) -> list[DeviceInfo]:
        if callable(getattr(self.preview_grid, "preview_targets", None)):
            candidates = self.preview_grid.preview_targets()
        else:
            candidates = usb_by_serial.values()

        targets = [
            usb_by_serial[device.serial]
            for device in candidates
            if device.serial in usb_by_serial and not self._is_inspector_active_for_serial(device.serial)
        ]
        target_sig = tuple((_device_connection_key(device), device.state) for device in targets)
        if self._preview_worker is not None and target_sig != self._last_target_signature:
            self._last_target_signature = target_sig
            for serial in self._preview_worker.update_devices(targets):
                self._clear_preview_source(serial)
        return targets

    def _stop_preview_worker(self) -> None:
        if self._preview_worker is not None:
            self._preview_worker.close()
            self._preview_worker = None
        self._preview_paths = None
        if hasattr(self, "_preview_sources"):
            self._preview_sources.clear()

    def _open_preview_devices(
        self,
        serials: list[str],
        *,
        ask_choice_fn: Callable[[int], bool | None] | None = None,
        skipped: str = "",
    ) -> None:
        if skipped:
            self._set_feedback(skipped, style="Warning.TLabel", duration=12.0)
        if not serials:
            return
        device_names = getattr(self, "_device_names", {})
        if len(serials) <= 3:
            devices_info = [(s, device_names.get(s)) for s in serials]
            self._open_inspector_devices(devices_info, return_tab=self.preview_grid)
            return

        # > 3 устройств: явно предлагаем выбор (без тихого урезания!)
        if ask_choice_fn is not None:
            choice = ask_choice_fn(len(serials))
        else:
            msg = (
                f"Доступно по USB: {len(serials)} устройств.\n\n"
                "Одновременно во встроенный экран можно поместить до 3 устройств бок о бок.\n\n"
                "Открыть все выбранные устройства в отдельных окнах?\n"
                "• Нажмите «Да», чтобы открыть все в отдельных окнах.\n"
                "• Нажмите «Нет», чтобы скорректировать выбор в Парке."
            )
            if skipped:
                msg = f"{skipped}\n\n{msg}"
            choice = messagebox.askyesno(
                "Открытие экранов",
                msg,
                parent=self.root,
            )

        if choice:  # «Да» -> Открыть в отдельных окнах
            self._open_devices_in_separate_windows(serials)
        else:
            # «Нет» -> Скорректировать выборку (остаёмся в Парке, без урезания!)
            self._set_feedback(
                f"Выбрано {len(serials)} устройств. Выберите до 3 устройств для встроенного режима или откройте их в отдельных окнах.",
                duration=4.0,
            )

    def _open_devices_in_separate_windows(self, serials: list[str]) -> None:
        """Передаёт выбранные в «Парке» устройства фоновой очереди scrcpy."""
        if not serials:
            return

        manager = getattr(self.controller, "scrcpy_manager", None)
        if not manager or not self.controller.scrcpy_info.found:
            messagebox.showwarning(
                "scrcpy недоступен",
                "scrcpy не найден. Проверьте пути к утилитам.",
                parent=self.root,
            )
            return

        if getattr(self, "launch_queue", None) is None:
            messagebox.showwarning(
                "Очередь запуска недоступна",
                "Не удалось поставить окна scrcpy в очередь. Перезапустите DroidHub.",
                parent=self.root,
            )
            return

        device_names = getattr(self, "_device_names", {})
        titles = {serial: device_names.get(serial) or serial for serial in serials}
        self._launch_scrcpy(serials, titles=titles, extra_args=["--stay-awake"])

    def _open_inspector_devices(
        self, devices: list[tuple[str, str | None]], *, return_tab: ttk.Frame
    ) -> None:
        blocked: list[str] = []
        allowed: list[tuple[str, str | None]] = []
        mgr = getattr(self.controller, "scrcpy_manager", None)
        for serial, name in devices:
            is_pending = bool(
                self.launch_queue is not None and self.launch_queue.is_queued_or_launching(serial)
            )
            is_live = bool(mgr is not None and mgr.is_running(serial))
            if is_pending or is_live:
                blocked.append(serial)
            else:
                allowed.append((serial, name))

        if blocked:
            self._set_feedback(
                f"Нельзя открыть инспектор: для {', '.join(blocked)} уже запущен или ожидает внешний scrcpy.",
                style="Warning.TLabel",
                duration=6.0,
            )
        if not allowed:
            return

        self._inspector_return_tab = return_tab
        handoff = frozenset(serial for serial, _ in allowed)
        self._inspector_handoff = handoff
        self.notebook.select(self.inspector_panel)
        self._on_preview_tab_changed(None)
        deadline = time.monotonic() + 5

        def open_after_preview() -> None:
            if self._is_closing or self._inspector_handoff is not handoff:
                return
            if any(self._is_video_active_for_serial(serial) for serial in handoff):
                if time.monotonic() < deadline:
                    self.root.after(50, open_after_preview)
                    return
                self._close_inspector()
                self._set_feedback("Предпросмотр ещё удерживает экран. Повторите открытие.", style="Warning.TLabel")
                return
            try:
                current = (
                    self._inspector_usb_connections(handoff)
                    if self._usb_inventory_state == "ok"
                    else dict.fromkeys(handoff, ("unverified", None, None))
                )
                self.inspector_panel.set_devices(allowed, usb_connections=current)
            finally:
                self._inspector_handoff = frozenset()

        open_after_preview()

    def _inspector_usb_connections(
        self, serials: Iterable[str],
    ) -> dict[str, InspectorUSBConnection]:
        devices = {device.serial: device for device in self._link_usb_devices}
        connections = {}
        for serial in serials:
            status = self._phone_usb_state(serial)
            device = devices.get(serial)
            transport = device.transport_id if device is not None else None
            instance = device.adb_server_instance if device is not None else None
            if not is_transport_id(transport):
                transport = None
                if status == "ready" and instance is not None:
                    status = "unverified"
            elif status == "ready" and has_transport_conflict(self._link_usb_devices, transport):
                status = "ambiguous"
            connections[serial] = (status, transport, instance)
        return connections

    def _close_inspector(self) -> None:
        self._inspector_handoff = frozenset()
        self.inspector_panel.stop()
        self.notebook.select(getattr(self, "_inspector_return_tab", self.park_view))
        self._on_preview_tab_changed(None)

    def _close_preview_devices(self, serials: list[str]) -> None:
        """Закрывает выбранные окна и отменяет их ожидающие запуски."""
        if self._is_closing or not serials:
            return

        requested = dict.fromkeys(serials)
        pending = [serial for serial in self._pending_scrcpy if serial not in requested]
        canceled = len(self._pending_scrcpy) - len(pending)
        self._pending_scrcpy = pending

        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            queue_canceled = self.launch_queue.cancel(list(requested.keys()))
            canceled = max(canceled, len(queue_canceled))

        active = self.controller.scrcpy_manager.get_active_serials()
        stopped = 0
        failures: list[str] = []
        for serial in requested:
            if serial not in active:
                continue
            ok, message = self.controller.stop_device_scrcpy(serial)
            if ok:
                stopped += 1
            else:
                failures.append(message)

        for serial in requested:
            self._clear_preview_source(serial)

        self._sync_preview_scrcpy_windows()
        if not (stopped or canceled or failures):
            return
        self.trigger_refresh()
        status = f"Закрыто окон scrcpy: {stopped}"
        if canceled:
            status += f" · Отменено запусков: {canceled}"
        if hasattr(self, "status_msg_label"):
            self.status_msg_label.config(text=status, style="Status.TLabel")
        self._set_feedback(status, duration=8.0)
        if failures:
            messagebox.showwarning("Остановка scrcpy", "\n".join(failures), parent=self.root)

    def _sync_preview_scrcpy_windows(self) -> None:
        serials = set(self._pending_scrcpy)
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            serials.update(self.launch_queue.get_queued_serials())
        serials.update(self.controller.scrcpy_manager.get_active_serials())
        if self._preview_worker is not None:
            self._preview_worker.set_scrcpy_windows(serials)
        self.preview_grid.set_closeable_serials(serials)

    def _poll_preview(self) -> None:
        if self._is_closing:
            return

        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            self._pending_scrcpy = self.launch_queue.get_queued_serials()
            all_fb = self.launch_queue.get_all_feedback()
            for s, item in all_fb.items():
                prev_state = self._previous_queue_feedback.get(s)
                if prev_state != item.state:
                    self._previous_queue_feedback[s] = item.state
                    dev = self.controller.get_device(s)
                    dev_name = dev.display_name if dev else s
                    if item.state == "success":
                        self._set_feedback(f"Запущено окно scrcpy для {dev_name}.", duration=8.0)
                    elif item.state == "failed":
                        err_msg = item.error or "Неизвестная ошибка"
                        self._set_feedback(f"Ошибка запуска {dev_name}: {err_msg}", style="Warning.TLabel", duration=12.0)
        elif self._pending_scrcpy:
            serials = set(self._pending_scrcpy)
            if self._preview_worker is None or not self._preview_worker.has_video_for(serials):
                pending, self._pending_scrcpy = self._pending_scrcpy, []
                self._start_scrcpy_windows(pending)

        if self._preview_worker is not None or self.notebook.select() == str(self.preview_grid):
            self._sync_preview_scrcpy_windows()

        if self.notebook.select() != str(self.preview_grid):
            if self._preview_worker is not None:
                self._preview_worker.drain()
            return

        usb_by_serial = self._preview_usb_devices()
        self._recheck_preview_connections(usb_by_serial)
        targets = self._sync_preview_targets(usb_by_serial)

        if self._preview_worker is not None:
            frames = self._preview_worker.drain()
            enrolled_by_serial = {d.serial: d for d in targets}
            for serial, png in frames.items():
                if serial in enrolled_by_serial:
                    self.preview_grid.set_preview(serial, png)
                    self._preview_connection_keys[serial] = _device_connection_key(enrolled_by_serial[serial])

            if callable(getattr(self.preview_grid, "set_preview_source", None)):
                for serial in enrolled_by_serial:
                    source = None
                    if callable(getattr(self._preview_worker, "source_for", None)):
                        source = self._preview_worker.source_for(serial)
                    if getattr(self, "_preview_sources", {}).get(serial) != source:
                        if not hasattr(self, "_preview_sources"):
                            self._preview_sources = {}
                        self._preview_sources[serial] = source
                        self.preview_grid.set_preview_source(serial, source)

    def _is_video_active_for_serial(self, serial: str) -> bool:
        worker = self._preview_worker
        return worker is not None and worker.has_video_for({serial})

    def _is_inspector_active_for_serial(self, serial: str) -> bool:
        panel = getattr(self, "inspector_panel", None)
        return serial in getattr(self, "_inspector_handoff", ()) or (
            panel is not None and panel.has_active_serial(serial)
        )

    def _get_device_title(self, serial: str) -> str | None:
        local_name = self._local_device_names.get(serial)
        if local_name:
            return local_name
        if hasattr(self, "_accepted_device_names") and serial in self._accepted_device_names:
            return self._accepted_device_names[serial]
        dev = self.controller.get_device(serial)
        if dev:
            return dev.model_display
        return None

    def retry_failed_scrcpy(self, serials: list[str] | None = None) -> list[str]:
        """Повторяет запуск для устройств с ошибкой запуска."""
        if not hasattr(self, "launch_queue") or self.launch_queue is None:
            return []
        retried = self.launch_queue.retry_failed(serials)
        if retried:
            self._set_feedback(f"Повтор запуска для {len(retried)} устройств…", duration=8.0)
            self._sync_preview_scrcpy_windows()
            self.trigger_refresh()
        else:
            self._set_feedback("Нет устройств с ошибкой для повтора.", duration=4.0)
        return retried

    def _launch_scrcpy(
        self,
        serials: list[str],
        *,
        titles: dict[str, str] | None = None,
        extra_args: list[str] | None = None,
    ) -> None:
        """Добавляет выбранные устройства в неблокирующую фоновую очередь запуска."""
        if not serials:
            return

        eligible: list[str] = []
        network_skipped: list[str] = []
        inspector_skipped: list[str] = []

        for serial in serials:
            if is_network_serial(serial):
                network_skipped.append(serial)
                continue
            dev = self.controller.get_device(serial)
            if dev and dev.is_network:
                network_skipped.append(serial)
                continue
            if ScreenSection._is_inspector_active_for_serial(self, serial):
                inspector_skipped.append(serial)
                continue
            eligible.append(serial)

        skipped = []
        if network_skipped:
            skipped.append(f"пропущено сетевых устройств: {len(network_skipped)}")
        if inspector_skipped:
            skipped.append(f"Открыты в инспекторе: {', '.join(inspector_skipped)}")
        suffix = (" · " + " · ".join(skipped)) if skipped else ""
        if not eligible:
            self._set_feedback(
                "Нет телефонов для запуска." + suffix, style="Warning.TLabel", duration=6.0,
            )
            return

        if titles is None:
            titles = {s: title for s in eligible if (title := self._get_device_title(s))}

        enqueued: list[str] = []
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            if extra_args:
                enqueued = self.launch_queue.enqueue(eligible, titles=titles, extra_args=extra_args)
            else:
                enqueued = self.launch_queue.enqueue(eligible, titles=titles)
            self._pending_scrcpy = self.launch_queue.get_queued_serials()
        else:
            self._start_scrcpy_windows(eligible)
            return

        self._sync_preview_scrcpy_windows()

        if enqueued:
            msg = f"В очереди на запуск окон scrcpy: {len(enqueued)}"
            self._set_feedback(msg + suffix, duration=8.0)
        else:
            msg = "Выбранные устройства уже запущены или находятся в очереди."
            self._set_feedback(msg + suffix, duration=5.0)

        self.trigger_refresh()

    def _start_scrcpy_windows(self, serials: list[str]) -> None:
        started, msgs = self.controller.start_selected_usb_devices(serials)
        msg_text = "\n".join(msgs)
        if started > 0:
            self._set_feedback(f"Запущено окон scrcpy: {started}", duration=8.0)
        else:
            messagebox.showwarning("Результат запуска scrcpy", msg_text, parent=self.root)
        self.trigger_refresh()

    def stop_all_scrcpy(self) -> None:
        """Закрывает все активные окна scrcpy."""
        self._pending_scrcpy.clear()
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            self.launch_queue.cancel(self.launch_queue.get_queued_serials())
        stopped = self.controller.stop_all_scrcpy()
        self._set_feedback(f"Остановлено окон scrcpy: {stopped}", duration=6.0)
        for dev in self._link_usb_devices:
            self._clear_preview_source(dev.serial)
        self._sync_preview_scrcpy_windows()
        self.trigger_refresh()
