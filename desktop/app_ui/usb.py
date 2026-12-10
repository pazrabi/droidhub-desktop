"""Обновление данных ADB и окно локальных USB-устройств."""

from __future__ import annotations

import logging
import platform
import queue
import time
import tkinter as tk
from datetime import datetime
from tkinter import messagebox, ttk

from desktop.adb_client import DeviceInfo, is_network_serial
from desktop.app_ui.phone import _CARD_USB_LABELS
from desktop.park_device_row import DeviceRow
from desktop.usb_diagnostics import summarize_usb_devices

logger = logging.getLogger(__name__)


class USBSection:
    """Обновление данных ADB и окно локальных USB-устройств."""

    def _init_usb(self) -> None:
        # Выбранные серийные номера (чекбоксы)
        self.checked_serials: set[str] = set()

        # Флаг автообновления с явным указанием master=self.root
        self.auto_refresh_var = tk.BooleanVar(master=self.root, value=True)
        self._timer_id: str | None = None

        # Очередь и опрос для локальных устройств (USB / ADB)
        self._device_queue: queue.Queue = queue.Queue()
        self._device_poll_timer: str | None = None
        self._usb_inventory_state = "pending"
        self._usb_inventory_error: str | None = None

        self._link_usb_devices: list[DeviceInfo] = []

    def _create_usb_tab_widgets(self, parent: ttk.Frame) -> None:
        """Создает элементы управления для вкладки локальных USB-устройств."""
        toolbar = ttk.Frame(parent, padding="0 4 0 4")
        toolbar.pack(fill=tk.X)

        back_btn = ttk.Button(
            toolbar,
            text="← В Парк",
            style="Quiet.TButton",
            command=self.show_park,
        )
        back_btn.pack(side=tk.LEFT, padx=(0, 8))

        refresh_btn = ttk.Button(toolbar, text="Обновить", command=self.trigger_refresh)
        refresh_btn.pack(side=tk.LEFT, padx=(0, 6))

        auto_check = ttk.Checkbutton(
            toolbar,
            text="Автообновление",
            variable=self.auto_refresh_var,
        )
        auto_check.pack(side=tk.LEFT, padx=6)

        # Кнопки групповых действий
        start_selected_btn = ttk.Button(
            toolbar,
            text="Открыть выбранные USB",
            style="Primary.TButton",
            command=self.start_selected_usb,
        )
        start_selected_btn.pack(side=tk.LEFT, padx=12)

        stop_all_btn = ttk.Button(
            toolbar,
            text="Закрыть все окна",
            command=self.stop_all_scrcpy,
        )
        stop_all_btn.pack(side=tk.LEFT, padx=4)

        self.btn_retry_failed = ttk.Button(
            toolbar,
            text="Повторить сбои",
            command=self.retry_failed_scrcpy,
            state=tk.DISABLED,
        )
        self.btn_retry_failed.pack(side=tk.LEFT, padx=4)

        self.usb_diagnostics_label = ttk.Label(
            parent, text="USB · Ожидание списка ADB", style="Status.TLabel",
        )
        self.usb_diagnostics_label.pack(fill=tk.X, padx=4, pady=(4, 2))

        # Таблица обнаруженных устройств
        table_frame = ttk.Frame(parent, padding="0 4 0 4")
        table_frame.pack(fill=tk.BOTH, expand=True)

        columns = ("serial", "model", "type", "state", "scrcpy")
        self.tree = ttk.Treeview(
            table_frame,
            columns=columns,
            show="tree headings",
            selectmode="browse",
        )

        self.tree.heading("#0", text="[✓] Выбор", anchor=tk.W)
        self.tree.heading("serial", text="Серийный номер / ID", anchor=tk.W)
        self.tree.heading("model", text="Модель", anchor=tk.W)
        self.tree.heading("type", text="Тип подключения", anchor=tk.CENTER)
        self.tree.heading("state", text="Состояние ADB", anchor=tk.CENTER)
        self.tree.heading("scrcpy", text="Окно scrcpy", anchor=tk.CENTER)

        self.tree.column("#0", width=80, stretch=False)
        self.tree.column("serial", width=180, stretch=True)
        self.tree.column("model", width=180, stretch=True)
        self.tree.column("type", width=140, stretch=False, anchor=tk.CENTER)
        self.tree.column("state", width=220, stretch=True, anchor=tk.CENTER)
        self.tree.column("scrcpy", width=120, stretch=False, anchor=tk.CENTER)

        scrollbar = ttk.Scrollbar(table_frame, orient=tk.VERTICAL, command=self.tree.yview)
        self.tree.configure(yscrollcommand=scrollbar.set)

        self.tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrollbar.pack(side=tk.RIGHT, fill=tk.Y)

        # События таблицы
        self.tree.bind("<Button-1>", self._on_tree_click)
        self.tree.bind("<Double-1>", self._on_tree_double_click)
        self.tree.bind("<space>", self._on_tree_space)
        self.tree.bind("<Button-3>", self._on_context_menu)
        if platform.system() == "Darwin":
            self.tree.bind("<Button-2>", self._on_context_menu)

        # Контекстное меню
        self.menu = tk.Menu(self.root, tearoff=0)
        self.menu.add_command(label="▶ Запустить окно scrcpy", command=self._start_selected_single)
        self.menu.add_command(label="⏹ Закрыть окно scrcpy", command=self._stop_selected_single)
        self.menu.add_command(label="🔄 Повторить запуск", command=self._retry_selected_single)
        self.menu.add_separator()
        self.menu.add_command(label="📋 Скопировать серийный номер", command=self._copy_serial)

        # Панель действий для выбранной строки
        row_actions = ttk.Frame(parent, padding="0 4 0 4")
        row_actions.pack(fill=tk.X)

        self.btn_single_start = ttk.Button(
            row_actions,
            text="Открыть окно",
            command=self._start_selected_single,
        )
        self.btn_single_start.pack(side=tk.LEFT, padx=(0, 6))

        self.btn_single_stop = ttk.Button(
            row_actions,
            text="Закрыть окно",
            command=self._stop_selected_single,
        )
        self.btn_single_stop.pack(side=tk.LEFT, padx=6)

        hint_label = ttk.Label(
            row_actions,
            text="Двойной клик открывает или закрывает окно scrcpy",
            style="Status.TLabel",
        )
        hint_label.pack(side=tk.RIGHT, padx=6)

    def _update_binary_status_labels(self) -> None:
        """Обновляет индикаторы наличия утилит adb и scrcpy."""
        adb = self.controller.adb_info
        if adb.found:
            self.adb_status_label.config(
                text="● ADB",
                style="Success.TLabel",
            )
        else:
            self.adb_status_label.config(
                text="● ADB не найден",
                style="Warning.TLabel",
            )

        scrcpy = self.controller.scrcpy_info
        if scrcpy.found:
            self.scrcpy_status_label.config(
                text="● scrcpy",
                style="Success.TLabel",
            )
        else:
            self.scrcpy_status_label.config(
                text="● scrcpy не найден",
                style="Warning.TLabel",
            )

    def trigger_refresh(self) -> None:
        """Инициирует неблокирующее фоновое обновление списка устройств."""
        if self._is_closing:
            return
        try:
            if hasattr(self.root, "winfo_exists") and not self.root.winfo_exists():
                return
            if time.time() >= getattr(self, "_feedback_expires_at", 0.0) or not getattr(self, "_feedback_message", None):
                self.status_msg_label.config(text="Обновление списка устройств...", style="Status.TLabel")
        except Exception:
            pass

        device_q = self._device_queue

        # Коллбеки выполняются в фоновом потоке AdbRefreshWorker.
        # Они изолированы от вызовов Tk и НЕ захватывают ссылку на self (DesktopApp),
        # гарантируя отсутствие операций Tk и уничтожения объектов Tk в фоновом потоке.
        def on_success(devices: list[DeviceInfo]) -> None:
            device_q.put(("success", devices))

        def on_error(err: str) -> None:
            device_q.put(("error", err))

        self.controller.refresh_devices_async(on_success=on_success, on_error=on_error)

    def _poll_device_queue(self) -> None:
        """Опрашивает очередь обновлений устройств ADB строго в главном потоке Tk."""
        if self._is_closing:
            return

        try:
            while not self._device_queue.empty():
                item = self._device_queue.get_nowait()
                if self._is_closing:
                    continue
                msg_type, payload = item
                if msg_type == "success":
                    self._render_devices(payload)
                elif msg_type == "error":
                    self._show_refresh_error(payload)
        except queue.Empty:
            pass
        except Exception:
            logger.exception("Исключение при опросе очереди устройств ADB")
        finally:
            if not self._is_closing:
                try:
                    if hasattr(self.root, "winfo_exists") and self.root.winfo_exists():
                        self._device_poll_timer = self.root.after(100, self._poll_device_queue)
                except Exception:
                    pass

    def _render_devices(self, devices: list[DeviceInfo], *, error: str | None = None) -> None:
        """Распределяет новый снимок USB по Парку, инспектору и списку устройств."""
        try:
            if self._is_closing or not self.root.winfo_exists():
                return
        except Exception:
            return

        diagnostics = summarize_usb_devices(devices)
        if diagnostics.status == "empty_list":
            summary = "USB · ADB пока не видит устройств"
        else:
            summary = (
                f"USB · Готовы {diagnostics.ready_count} · "
                f"Ждут авторизации {diagnostics.unauthorized_count} · "
                f"Офлайн {diagnostics.offline_count} · "
                f"Неоднозначные записи {diagnostics.ambiguous_count}"
            )
        self.usb_diagnostics_label.configure(text=summary, style="Status.TLabel")
        previous_battery_scopes = {
            serial: self._current_script_scope([serial])
            for serial, (_, measured_at) in self._phone_batteries.items()
            if measured_at
        }
        self._link_usb_devices = list(devices)
        self._usb_inventory_error = error
        self._usb_inventory_state = "error" if error is not None else "ok"
        if error is None:
            self.inspector_panel.sync_usb_connections(
                self._inspector_usb_connections(self.inspector_panel.target_serials())
            )
        self._sync_usb_setup()
        for serial, previous_scope in previous_battery_scopes.items():
            if (
                error is not None
                or self._phone_usb_state(serial) != "ready"
                or self._current_script_scope([serial]) != previous_scope
            ):
                self._phone_batteries[serial] = (self._phone_batteries[serial][0], 0.0)
        seen_at = datetime.now().strftime("%H:%M:%S")
        self.park_view.set_devices([
            DeviceRow(
                device_id=device.serial,
                name=self._local_device_names.get(device.serial, self._accepted_device_names.get(device.serial)),
                model=device.model_display,
                status=_CARD_USB_LABELS[self._phone_usb_state(device.serial)],
                last_seen=seen_at,
                usb_info=getattr(device, "usb_info", None),
                product=getattr(device, "product", None),
                device_code=getattr(device, "device_code", None),
                transport_id=getattr(device, "transport_id", None),
            )
            for device in devices
            if device.serial and not device.is_network and not is_network_serial(device.serial)
            and not device.serial.lower().startswith("emulator-")
        ])
        self._refresh_phone_card()
        self._update_park_inventory()
        self._recheck_scenario_targets()
        self._update_link_panel()
        self._sync_preview_devices()
        if error is None and any(device.is_ready and not device.is_network for device in devices):
            if hasattr(self, "_trigger_warmup_auto_dispatch"):
                self._trigger_warmup_auto_dispatch()

        self._render_usb_table(devices)

    def _render_usb_table(self, devices: list[DeviceInfo]) -> None:
        # Сохраняем текущее выделение
        selected_item = self.tree.selection()
        selected_serial = None
        if selected_item:
            item_data = self.tree.item(selected_item[0])
            if item_data.get("values"):
                selected_serial = str(item_data["values"][0])

        # Очищаем дерево
        for item in self.tree.get_children():
            self.tree.delete(item)

        usb_count = 0
        net_count = 0
        unauthorized_count = 0
        active_scrcpy_count = len(self.controller.scrcpy_manager.get_active_serials())

        # Удаляем из checked_serials те, что больше не подключены
        current_serials = {dev.serial for dev in devices}
        self.checked_serials = {s for s in self.checked_serials if s in current_serials}

        for dev in devices:
            if dev.is_network or is_network_serial(dev.serial):
                net_count += 1
            elif dev.usb_info:
                usb_count += 1

            if dev.state.lower() == "unauthorized":
                unauthorized_count += 1

            is_running = self.controller.scrcpy_manager.is_running(dev.serial)
            fb = self.launch_queue.get_feedback(dev.serial) if hasattr(self, "launch_queue") and self.launch_queue else None

            if is_running:
                scrcpy_status = "● Запущен"
            elif hasattr(self, "launch_queue") and self.launch_queue and self.launch_queue.is_queued_or_launching(dev.serial):
                if fb and fb.state == "launching":
                    scrcpy_status = "● Запуск…"
                else:
                    scrcpy_status = "○ В очереди"
            elif fb and fb.state == "failed":
                scrcpy_status = "✕ Сбой"
            else:
                scrcpy_status = "○ Остановлен"

            is_checked = dev.serial in self.checked_serials
            check_mark = "[✓]" if is_checked else "[ ]"

            item_id = self.tree.insert(
                "",
                tk.END,
                text=check_mark,
                values=(
                    dev.serial,
                    dev.model_display,
                    dev.connection_type,
                    dev.state_display,
                    scrcpy_status,
                ),
            )

            # Восстанавливаем выделение
            if dev.serial == selected_serial:
                self.tree.selection_set(item_id)

        # Обновляем сводку
        queued_count = len(self.launch_queue.get_queued_serials()) if hasattr(self, "launch_queue") and self.launch_queue else 0
        transports = f"USB: {usb_count}, по сети: {net_count}"
        other_count = len(devices) - usb_count - net_count
        if other_count:
            transports += f", прочие: {other_count}"
        summary_text = f"В списке ADB: {len(devices)} ({transports}) | Окон scrcpy: {active_scrcpy_count}"
        if queued_count > 0:
            summary_text += f" | В очереди: {queued_count}"
        self.summary_label.config(text=summary_text)

        if hasattr(self, "btn_retry_failed"):
            failed = self.launch_queue.get_failed_serials() if hasattr(self, "launch_queue") and self.launch_queue else []
            if failed:
                self.btn_retry_failed.config(state=tk.NORMAL, text=f"Повторить сбои ({len(failed)})")
            else:
                self.btn_retry_failed.config(state=tk.DISABLED, text="Повторить сбои")

        if time.time() < getattr(self, "_feedback_expires_at", 0.0) and getattr(self, "_feedback_message", None):
            self.status_msg_label.config(text=self._feedback_message, style=getattr(self, "_feedback_style", "Status.TLabel"))
        elif unauthorized_count > 0:
            self.status_msg_label.config(
                text=f"Ожидают разрешения USB: {unauthorized_count}",
                style="Warning.TLabel",
            )
        else:
            self.status_msg_label.config(text="Готово", style="Status.TLabel")

    def _show_refresh_error(self, err_text: str) -> None:
        """Отображает ошибку обновления устройств."""
        try:
            if self._is_closing or not self.root.winfo_exists():
                return
        except Exception:
            return
        self._pending_scrcpy.clear()
        self._render_devices([], error=err_text)
        summary = "USB · Ошибка чтения списка ADB" if self.controller.adb_info.found else "USB · ADB не найден"
        self.usb_diagnostics_label.configure(text=summary, style="Warning.TLabel")
        self.btn_retry_failed.configure(state=tk.DISABLED)
        self.status_msg_label.config(text=f"Ошибка: {err_text}", style="Warning.TLabel")

    def _schedule_auto_refresh(self) -> None:
        """Планирует следующее автообновление через 3 секунды."""
        if not self._is_closing:
            try:
                if hasattr(self.root, "winfo_exists") and self.root.winfo_exists():
                    var = getattr(self, "auto_refresh_var", None)
                    if var is not None and getattr(var, "_tk", None) is not None:
                        if var.get():
                            self.trigger_refresh()
                    self._timer_id = self.root.after(3000, self._schedule_auto_refresh)
            except Exception:
                pass

    def _on_tree_click(self, event: tk.Event) -> None:
        """Обрабатывает клик мышью по таблице для переключения чекбокса."""
        region = self.tree.identify("region", event.x, event.y)
        if region == "tree":  # Клик по колонке с чекбоксом (#0)
            item_id = self.tree.identify_row(event.y)
            if item_id:
                self._toggle_check(item_id)

    def _on_tree_space(self, event: tk.Event) -> str:
        """Переключает чекбокс при нажатии клавиши Пробел."""
        selected = self.tree.selection()
        if selected:
            self._toggle_check(selected[0])
        return "break"

    def _toggle_check(self, item_id: str) -> None:
        """Инвертирует состояние чекбокса для строки таблицы."""
        values = self.tree.item(item_id, "values")
        if not values:
            return
        serial = str(values[0])
        if serial in self.checked_serials:
            self.checked_serials.remove(serial)
            self.tree.item(item_id, text="[ ]")
        else:
            self.checked_serials.add(serial)
            self.tree.item(item_id, text="[✓]")

    def _on_tree_double_click(self, event: tk.Event) -> None:
        """Двойной клик запускает scrcpy (если не запущен) или закрывает его."""
        item_id = self.tree.identify_row(event.y)
        region = self.tree.identify_region(event.x, event.y)
        if not item_id or region == "heading":
            return

        values = self.tree.item(item_id, "values")
        if not values:
            return
        serial = str(values[0])
        if self.controller.scrcpy_manager.is_running(serial):
            self.controller.stop_device_scrcpy(serial)
            self._set_feedback(f"Окно scrcpy закрыто для '{serial}'.", duration=5.0)
        elif hasattr(self, "launch_queue") and self.launch_queue and self.launch_queue.is_queued_or_launching(serial):
            self.launch_queue.cancel([serial])
            self._set_feedback(f"Запуск отменен для '{serial}'.", duration=5.0)
        else:
            self._launch_scrcpy([serial])
        self._sync_preview_scrcpy_windows()
        self.trigger_refresh()

    def _on_context_menu(self, event: tk.Event) -> None:
        """Открывает контекстное меню по правому клику."""
        item_id = self.tree.identify_row(event.y)
        if item_id:
            self.tree.selection_set(item_id)
            self.menu.post(event.x_root, event.y_root)

    def _get_selected_serial(self) -> str | None:
        """Возвращает серийный номер выделенной строки."""
        selected = self.tree.selection()
        if not selected:
            return None
        values = self.tree.item(selected[0], "values")
        if values:
            return str(values[0])
        return None

    def _start_selected_single(self) -> None:
        """Запускает scrcpy для одного выделенного устройства."""
        serial = self._get_selected_serial()
        if not serial:
            messagebox.showinfo("Запуск scrcpy", "Выберите устройство в таблице.", parent=self.root)
            return
        self._launch_scrcpy([serial])

    def _stop_selected_single(self) -> None:
        """Останавливает scrcpy для одного выделенного устройства."""
        serial = self._get_selected_serial()
        if not serial:
            messagebox.showinfo("Остановка scrcpy", "Выберите устройство в таблице.", parent=self.root)
            return
        self._close_preview_devices([serial])

    def _retry_selected_single(self) -> None:
        """Повторяет запуск для выделенного устройства с ошибкой."""
        serial = self._get_selected_serial()
        if not serial:
            messagebox.showinfo("Повтор запуска", "Выберите устройство в таблице.", parent=self.root)
            return
        retried = self.retry_failed_scrcpy([serial])
        if not retried:
            self._launch_scrcpy([serial])

    def _copy_serial(self) -> None:
        """Копирует серийный номер выделенного устройства в буфер обмена."""
        serial = self._get_selected_serial()
        if serial:
            self.root.clipboard_clear()
            self.root.clipboard_append(serial)
            self.status_msg_label.config(text=f"Скопировано: {serial}")

    def start_selected_usb(self) -> None:
        """Запускает окна scrcpy для всех отмеченных галочками USB-устройств."""
        serials_to_start: list[str] = []
        if self.checked_serials:
            serials_to_start = list(self.checked_serials)
        else:
            sel = self._get_selected_serial()
            if sel:
                serials_to_start = [sel]
            else:
                messagebox.showinfo(
                    "Запуск scrcpy",
                    "Отметьте галочками [✓] нужные USB-телефоны в таблице.",
                    parent=self.root,
                )
                return

        self._launch_scrcpy(serials_to_start)
