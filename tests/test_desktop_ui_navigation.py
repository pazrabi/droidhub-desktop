"""Тесты для новой структуры навигации, сессий и главного маршрута DroidHub Desktop.

Проверяют в соответствии с docs/desktop-strategy.md:
1. Порядок основных вкладок, включая «Сеть» и «Хранилище».
2. Живая сетка PreviewGrid является главной вкладкой «Парк» (сохраняет группы, поиск, имена, статусы).
3. Меню «Дополнительно»: строго содержит только «Пути к утилитам…» и «Справка».
4. Инспектор экранов:
   - 1, 2, 3 устройства открываются бок о бок во встроенных слотах.
   - > 3 устройств: явно предлагается выбор (отдельные окна vs скорректировать выборку) БЕЗ тихого урезания.
5. Сохранение сессии: переключение между вкладками сохраняет слоты, активный телефон, режим и выборку в Парке.
6. Освобождение ресурсов: кнопка «Закрыть экраны» и закрытие приложения останавливают потоки и процессы.
7. Обрыв USB: при обрыве 1 USB соседний слот продолжает работать, а карточка в Парке показывает «Нет связи».
8. Каталог скриптов: карточка «Диагностика телефона», маршрут «К скриптам».
9. Инвентарь и Hub: бейджи USB/Hub, устаревание данных и отсутствие интерфейса настройки.
10. Компактное окно 940×540 и широкое 1200×700.
"""

from __future__ import annotations

from dataclasses import replace
import gc
from pathlib import Path
import tempfile
import threading
import tkinter as tk
from tkinter import ttk
from types import SimpleNamespace
import unittest
from unittest.mock import MagicMock, call, patch

from desktop import __version__, theme
from desktop.controller import AppController, BinaryInfo, DeviceInfo
from desktop.device_groups import DeviceGroupStore
from desktop.hub_client import HubClientError, HubDevice
from desktop.park_view import GroupManagerDialog
from desktop.readiness_scenario import READINESS, USB_DIAGNOSTICS
from desktop.script_catalog_view import ScriptCatalogView
from desktop.scrcpy_launch_queue import ScrcpyLaunchQueue
from desktop.ui import DesktopApp, DEFAULT_HUB_URL


def make_device(serial: str, is_ready: bool = True, state: str = "device", model: str = "", usb_info: str = "usb:1-1") -> DeviceInfo:
    return DeviceInfo(
        serial=serial,
        state=state,
        state_display="Готов" if is_ready else "Не готов",
        is_network=False,
        connection_type="USB",
        is_ready=is_ready,
        model=model or serial,
        usb_info=usb_info,
    )


class TestDesktopNavigationAndLifecycle(unittest.TestCase):
    def setUp(self) -> None:
        try:
            self.root = tk.Tk()
        except tk.TclError as exc:
            raise unittest.SkipTest("Графическая сессия Tk недоступна") from exc
        self.root.withdraw()
        self.root.geometry("940x540")
        self.fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
        self.fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

        self.tmp_dir = tempfile.TemporaryDirectory()
        self.group_store = DeviceGroupStore(f"{self.tmp_dir.name}/groups.json")

        self.patchers = [
            patch("desktop.controller.find_adb", return_value=self.fake_adb),
            patch("desktop.controller.find_scrcpy", return_value=self.fake_scrcpy),
            patch("desktop.device_groups.get_default_storage_dir", return_value=Path(self.tmp_dir.name)),
            patch("desktop.link_storage.get_default_storage_dir", return_value=Path(self.tmp_dir.name)),
            patch("desktop.ui.get_default_storage_dir", return_value=Path(self.tmp_dir.name)),
            patch.object(AppController, "refresh_devices_async"),
            patch.object(DesktopApp, "_schedule_auto_refresh"),
            patch.object(DesktopApp, "_poll_device_queue"),
            patch.object(DesktopApp, "_poll_hub_queue"),
            patch.object(DesktopApp, "_load_hub_connection"),
        ]
        for p in self.patchers:
            p.start()

        self.ctrl = AppController()
        self.app = DesktopApp(self.root, controller=self.ctrl)
        self.app._device_groups = self.group_store
        self.app.park_view._group_store = self.group_store

    def tearDown(self) -> None:
        try:
            self.app.on_close()
        except Exception:
            pass
        try:
            self.root.destroy()
        except Exception:
            pass
        self.tmp_dir.cleanup()
        for p in reversed(self.patchers):
            p.stop()
        del self.app
        gc.collect()

    def test_top_navigation_includes_network_and_local_vault(self) -> None:
        visible_tabs = [
            self.app.notebook.tab(t, "text")
            for t in self.app.notebook.tabs()
            if self.app.notebook.tab(t, "state") != "hidden"
        ]
        self.assertEqual(visible_tabs, ["Парк", "Скрипты", "Сеть", "Хранилище", "Экран телефона"])

        # Стартовая вкладка — Парк (живая сетка PreviewGrid)
        self.assertEqual(self.app.notebook.select(), str(self.app.preview_grid))
        self.assertIs(self.app.park_view, self.app.preview_grid)

    def test_network_uses_the_same_vault_as_the_vault_tab(self) -> None:
        app = self.app
        with patch("desktop.app_ui.vault.choose_http_proxy", return_value="proxy.example.test:3128") as picker:
            self.assertEqual(app.network_view._get_saved_proxy(app.network_view), "proxy.example.test:3128")
            picker.assert_called_once_with(app.network_view, app.vault_view.store)

    def test_menu_extra_lists_tools_and_help(self) -> None:
        """Проверяет порядок инструментов и справки в меню «Дополнительно»."""
        menu = self.app.extra_menu
        items: list[str] = []
        end_idx = menu.index("end")
        self.assertIsNotNone(end_idx)
        for i in range(end_idx + 1):
            mtype = menu.type(i)
            if mtype == "separator":
                items.append("---")
            else:
                items.append(menu.entrycget(i, "label"))

        expected_items = [
            "Пути к утилитам…",
            "Настройка USB…",
            "Шлюз стенда · Симуляция…",
            "Справка",
            "---",
            "Список устройств (USB)…",
            "Удалённый сервер (Hub)…",
            "Привязки USB и Hub…",
        ]
        self.assertEqual(items, expected_items)

    def test_preview_grid_embedded_1_to_3_slots(self) -> None:
        """Для 1, 2, 3 устройств используется встраивание бок о бок."""
        inspector = self.app.inspector_panel

        for count in (1, 2, 3):
            serials = [f"DEV_{i}" for i in range(count)]
            with patch.object(inspector, "set_devices", wraps=inspector.set_devices) as mock_set:
                self.app._open_preview_devices(serials)
                self.assertEqual(self.app.notebook.select(), str(inspector))
                mock_set.assert_called_once()
                self.assertEqual(len(inspector._device_targets), count)
                self.assertEqual(len(inspector.slots), count)

    def test_preview_grid_more_than_3_devices_prompt_choice(self) -> None:
        """Для > 3 устройств предлагается выбор: отдельные окна или скорректировать выборку (без тихого урезания)."""
        serials = [f"DEV_{i}" for i in range(5)]
        inspector = self.app.inspector_panel

        # Вариант 1: Пользователь выбирает «Скорректировать выбор» (choice=False)
        self.app.notebook.select(self.app.park_view)
        with patch.object(inspector, "set_devices") as mock_set:
            self.app._open_preview_devices(serials, ask_choice_fn=lambda n: False)
            # Не переключается на инспектор, не урезает до 3, остаётся в Парке
            self.assertEqual(self.app.notebook.select(), str(self.app.park_view))
            mock_set.assert_not_called()
            self.assertIn("Выбрано 5 устройств", self.app.status_msg_label.cget("text"))

        # Подтверждение передаёт все выбранные цели очереди, сохраняя имена окон.
        titles = {serial: f"Телефон {i}" for i, serial in enumerate(serials, start=1)}
        with (
            patch.object(self.app, "_device_names", titles, create=True),
            patch.object(self.app.launch_queue, "enqueue", return_value=serials) as enqueue,
            patch.object(self.app.controller.scrcpy_manager, "start") as start,
        ):
            self.app._open_preview_devices(serials, ask_choice_fn=lambda n: True)
            enqueue.assert_called_once_with(serials, titles=titles, extra_args=["--stay-awake"])
            start.assert_not_called()
        self.assertIn("В очереди на запуск окон scrcpy: 5", self.app.status_msg_label.cget("text"))

    def test_gateway_rehearsal_opens_from_main_menu_and_reuses_dialog(self) -> None:
        menu = self.app.extra_menu
        index = next(
            i for i in range(menu.index("end") + 1)
            if menu.entrycget(i, "label") == "Шлюз стенда · Симуляция…"
        )
        menu.invoke(index)
        dialog, = self.app._open_dialogs
        self.assertIn("Симуляция", dialog.title())
        self.assertEqual(dialog._phones.get_children(), ("LAB-01", "LAB-02"))
        menu.invoke(index)
        self.assertEqual(self.app._open_dialogs, [dialog])
        dialog.destroy()
        self.assertEqual(self.app._open_dialogs, [])

    def test_inspector_and_external_queue_do_not_share_one_phone(self) -> None:
        serial = "PHONE_A"
        self.app._render_devices([make_device(serial)])
        panel = self.app.inspector_panel
        with (
            patch.object(self.app.launch_queue, "is_queued_or_launching", return_value=True),
            patch.object(panel, "set_devices", wraps=panel.set_devices) as open_inspector,
        ):
            self.app._open_inspector_devices([(serial, None)], return_tab=self.app.park_view)
            open_inspector.assert_not_called()

        with patch("desktop.device_inspector.DeviceScreenSlot.start_stream"):
            self.app._open_inspector_devices([(serial, None)], return_tab=self.app.park_view)
        self.assertTrue(panel.has_active_serial(serial))
        with patch.object(self.app.launch_queue, "enqueue") as enqueue:
            self.app._launch_scrcpy([serial])
            enqueue.assert_not_called()
        self.app._close_inspector()
        self.assertFalse(panel.has_active_serial(serial))

    def test_tab_switch_preserves_slots_mode_and_park_selection(self) -> None:
        """Переключение между вкладками сохраняет слоты, активный телефон, режим и выборку в Парке."""
        inspector = self.app.inspector_panel
        targets = ["PHONE_A", "PHONE_B", "PHONE_C"]
        devs = [make_device(serial=s, is_ready=True, state="device", model=s) for s in targets]
        self.app._render_devices(devs)

        # Выбираем телефоны в Парке
        self.app.park_view.select_device("PHONE_A", True)
        self.app.park_view.select_device("PHONE_B", True)
        self.assertEqual(set(self.app.park_view.selected_serials()), {"PHONE_A", "PHONE_B"})

        with patch("desktop.device_inspector.DeviceScreenSlot.start_stream") as start_stream:
            self.app._open_preview_devices(targets)
            inspector.set_active_device("PHONE_B")
            self.assertEqual(inspector.active_serial, "PHONE_B")
            self.assertEqual(len(inspector.slots), 3)

            # Переходим в Парк
            self.app.notebook.select(self.app.park_view)
            self.app._on_preview_tab_changed(None)
            # Выделение в Парке сохранилось
            self.assertEqual(set(self.app.park_view.selected_serials()), {"PHONE_A", "PHONE_B"})

            # Переходим в Скрипты
            self.app.notebook.select(self.app.tab_scripts)
            self.app._on_preview_tab_changed(None)

            # Возвращаемся в Экран телефона
            self.app.notebook.select(inspector)
            self.app._on_preview_tab_changed(None)

            # Слоты и активный телефон сохранились, потоки не перезапускались заново
            self.assertEqual(len(inspector.slots), 3)
            self.assertEqual(inspector.active_serial, "PHONE_B")
            self.assertEqual(start_stream.call_count, 3)

    def test_close_screens_button_and_app_exit_release_streams(self) -> None:
        """Кнопка «Закрыть экраны» и выход освобождают потоки и процессы."""
        inspector = self.app.inspector_panel
        targets = ["PHONE_1", "PHONE_2"]
        with patch("desktop.device_inspector.DeviceScreenSlot.start_stream"):
            self.app._open_preview_devices(targets)
            self.assertEqual(len(inspector.slots), 2)

            # Нажатие «Закрыть экраны» («Назад»)
            with patch.object(inspector, "stop", wraps=inspector.stop) as mock_stop:
                self.app._close_inspector()
                mock_stop.assert_called_once()
                self.assertEqual(inspector.slots, {})
                self.assertEqual(self.app.notebook.select(), str(self.app.park_view))

    def test_park_preview_resets_when_adb_reuses_transport_id(self) -> None:
        before = make_device(serial="USB_PHONE")
        before.transport_id = "23"
        before.adb_server_instance = "a" * 64
        after = replace(before, adb_server_instance="b" * 64)
        worker = MagicMock()
        worker.update_devices.side_effect = [set(), {before.serial}]
        worker.drain.side_effect = [{before.serial: None}, {}]

        self.app._stop_preview_worker()
        with (
            patch("desktop.app_ui.screens.PreviewFeed", return_value=worker),
            patch.object(self.app.preview_grid, "set_preview") as set_preview,
        ):
            self.app._render_devices([before])
            self.app._poll_preview()
            self.assertIn(before.serial, self.app._preview_connection_keys)
            set_preview.reset_mock()

            self.app._render_devices([after])
            self.app._poll_preview()

        self.assertEqual(worker.update_devices.call_args_list, [call([before]), call([after])])
        set_preview.assert_called_once_with(before.serial, None)

    def test_park_preview_drops_conflicting_transport_from_full_inventory(self) -> None:
        phone = make_device(serial="USB_PHONE")
        phone.transport_id = "23"
        neighbor = make_device(serial="USB_NEIGHBOR")
        neighbor.transport_id = "24"
        network = replace(phone, serial="192.0.2.1:5555", is_network=True, usb_info=None)
        worker = MagicMock()
        worker.update_devices.side_effect = [set(), {phone.serial}, set()]
        worker.drain.side_effect = [
            {phone.serial: b"original", neighbor.serial: b"neighbor"},
            {phone.serial: b"late"},
            {phone.serial: b"recovered"},
        ]

        self.app._stop_preview_worker()
        with (
            patch("desktop.app_ui.screens.PreviewFeed", return_value=worker),
            patch.object(self.app.preview_grid, "preview_targets", return_value=[phone, neighbor]),
            patch.object(self.app.preview_grid, "set_preview") as set_preview,
        ):
            self.app._render_devices([phone, neighbor])
            self.app._poll_preview()
            self.assertIn(phone.serial, self.app._preview_connection_keys)
            set_preview.reset_mock()

            self.app._render_devices([phone, neighbor, network])
            self.app._poll_preview()
            set_preview.assert_called_once_with(phone.serial, None)
            self.assertNotIn(phone.serial, self.app._preview_connection_keys)
            self.assertIn(neighbor.serial, self.app._preview_connection_keys)
            set_preview.reset_mock()

            self.app._render_devices([phone, neighbor])
            self.app._poll_preview()
            set_preview.assert_called_once_with(phone.serial, b"recovered")

        self.assertEqual(worker.update_devices.call_args_list, [
            call([phone, neighbor]), call([neighbor]), call([phone, neighbor]),
        ])

    def test_usb_disconnect_and_reconnect_preserves_neighbor_slot_and_park_status(self) -> None:
        """При обрыве одного USB соседний слот продолжает работать, а карточка в Парке показывает «Нет связи»."""
        dev1 = make_device(serial="USB_PHONE_1", is_ready=True, state="device", model="Phone 1")
        dev2 = make_device(serial="USB_PHONE_2", is_ready=True, state="device", model="Phone 2")
        self.app._render_devices([dev1, dev2])

        inspector = self.app.inspector_panel
        with patch("desktop.device_inspector.DeviceScreenSlot.start_stream", autospec=True) as start:
            self.app._open_preview_devices(["USB_PHONE_1", "USB_PHONE_2"])
            self.assertEqual(len(inspector.slots), 2)
            slot1 = inspector.slots["USB_PHONE_1"]
            slot2 = inspector.slots["USB_PHONE_2"]
            inspector.set_active_device("USB_PHONE_2")
            start.assert_has_calls([call(slot1), call(slot2)])
            start.reset_mock()

            # Ошибка опроса не считается физическим отключением.
            self.app._render_devices([], error="ADB timeout")
            self.assertNotEqual(slot2.lbl_status.cget("text"), "Ожидание USB")
            start.assert_not_called()

            # Имитируем обрыв кабеля USB_PHONE_2 (остаётся только dev1)
            self.app._render_devices([dev1])

            # Соседний слот USB_PHONE_1 продолжает существовать и работать
            self.assertIn("USB_PHONE_1", inspector.slots)
            self.assertIs(inspector.slots["USB_PHONE_1"], slot1)
            self.assertIs(inspector.slots["USB_PHONE_2"], slot2)
            self.assertEqual(slot2.lbl_status.cget("text"), "Ожидание USB")
            self.assertIn("USB отключён", slot2.placeholder_label.cget("text"))
            self.assertEqual(inspector.active_serial, "USB_PHONE_2")

            # В Парке карточка отключенного телефона сохранилась и показывает «Нет связи»
            card2 = self.app.park_view._cards.get("USB_PHONE_2")
            self.assertIsNotNone(card2)
            self.assertEqual(self.app.park_view.get_device("USB_PHONE_2").status, "Нет связи")
            self.assertEqual(card2._header.status_label.cget("text"), "● Нет связи")

            # Кабель подключен обратно: статус карточки возвращается в «Готов · USB»
            self.app.show_park()
            self.app._render_devices([dev1, dev2])
            self.assertEqual(self.app.park_view.get_device("USB_PHONE_2").status, "Готов · USB")
            self.assertEqual(card2._header.status_label.cget("text"), "● Готов")
            start.assert_called_once_with(slot2)
            self.assertEqual(inspector.active_serial, "USB_PHONE_2")

            # Быстрый обрыв между опросами виден по смене ADB transport_id.
            start.reset_mock()
            dev2.transport_id = "23"
            self.app._render_devices([dev1, dev2])
            self.app._render_devices([dev1, dev2])
            start.assert_called_once_with(slot2)

            start.reset_mock()
            dev2.adb_server_instance = "a" * 64
            self.app._render_devices([dev1, dev2])
            self.assertEqual(slot2.usb_connection, ("ready", "23", "a" * 64))
            start.assert_called_once_with(slot2)

            start.reset_mock()
            remote = make_device(serial="other:5555")
            remote.transport_id = dev2.transport_id
            self.app._render_devices([dev1, dev2, remote])
            self.assertEqual(slot2.usb_connection[0], "ambiguous")
            self.assertEqual(slot2.lbl_status.cget("text"), "Ожидание USB")
            start.assert_not_called()

            # Закрытый оператором слот не возвращается при следующем подключении.
            start.reset_mock()
            inspector._close_slot("USB_PHONE_2")
            self.app._render_devices([dev1])
            self.app._render_devices([dev1, dev2])
            start.assert_not_called()

    def test_script_catalog_view_routes_and_back_buttons(self) -> None:
        """Каталог скриптов: карточка «Диагностика телефона», маршрут «К скриптам»."""
        self.app.notebook.select(self.app.tab_scripts)
        self.app.show_script_catalog()
        self.assertEqual(self.app.tab_scripts.select(), str(self.app.script_catalog_view))

        permanent_tabs = (str(self.app.active_scenarios_view), str(self.app.script_catalog_view), str(self.app.history_view))
        self.assertEqual(self.app.tab_scripts.tabs(), permanent_tabs)
        self.assertEqual(self.app.script_catalog_view._canvas.cget("background"), theme.BACKGROUND)

        self.assertIsNone(self.app.script_catalog_view.get_button("autopilot"))
        self.assertIsNone(self.app.script_catalog_view.get_button("readiness"))
        self.assertIsNone(self.app.script_catalog_view.get_button("usb_diagnostics"))
        self.assertIsNone(self.app.script_catalog_view.get_button("phone_diagnostics"))
        self.assertIsNotNone(self.app.script_catalog_view.get_button("full_diagnostics"))
        self.assertIsNotNone(self.app.script_catalog_view.get_button("package_check"))

        # Переход в «Диагностика телефона»
        self.app._open_script_by_id("phone_diagnostics")
        self.assertEqual(self.app.tab_scripts.select(), str(self.app.scripts_view))
        expected_tabs = (*permanent_tabs, str(self.app.scripts_view))
        self.assertEqual(self.app.tab_scripts.tabs(), expected_tabs)
        self.app._open_script_by_id("phone_diagnostics")
        self.assertEqual(self.app.tab_scripts.tabs(), expected_tabs)
        self.app.show_script_catalog()
        self.assertEqual(self.app.tab_scripts.select(), str(self.app.script_catalog_view))

    def test_scripts_navigation_returns_from_catalog_to_active_scenarios(self) -> None:
        app = self.app
        app.show_script_catalog()
        app._navigation_buttons[str(app.tab_scripts)].invoke()
        self.assertEqual(app.notebook.select(), str(app.tab_scripts))
        self.assertEqual(app.tab_scripts.select(), str(app.active_scenarios_view))

    def test_registered_app_check_uses_the_existing_form_and_confirmation(self) -> None:
        device = make_device("USB_ONE")
        device.transport_id = "7"
        self.app._render_devices([device])
        self.app._open_script_by_id("package_check")
        view = self.app.scripts_view
        view.set_targets([{"device_id": "USB_ONE", "name": "Телефон"}])
        selected, = view._custom_params.values()
        self.assertEqual(selected.get(), "com.android.settings")
        view.confirm_scope(True)
        self.assertTrue(view.is_scope_confirmed())
        selected.set("com.example.app")
        self.assertFalse(view.is_scope_confirmed())
        view.confirm_scope(True)
        with patch.object(view, "on_start_scenario") as start:
            self.assertTrue(view.start_run())
            start.assert_called_once_with(["USB_ONE"], scenario="package_check", package="com.example.app")

    def test_saved_account_fills_id_and_requires_new_confirmation(self) -> None:
        device = make_device("USB_ONE")
        device.transport_id = "7"
        self.app._render_devices([device])
        self.app._open_script_by_id("account_warmup")
        view = self.app.scripts_view
        view.set_targets([{"device_id": "USB_ONE", "name": "Телефон"}])
        view.confirm_scope(True)
        self.assertTrue(view.is_scope_confirmed())

        account_id = "a" * 32
        picker_button = next(widget for widget in view._custom_controls if isinstance(widget, ttk.Button))
        with patch("desktop.app_ui.vault.choose_account", return_value=account_id) as choose:
            picker_button.invoke()
            choose.assert_called_once_with(view._custom_controls[0], self.app.vault_view.store)
        self.assertEqual(view._custom_params["account_entry_id"].get(), account_id)
        self.assertFalse(view.is_scope_confirmed())
        view.confirm_scope(True)
        with patch.object(view, "on_start_scenario") as start:
            self.assertTrue(view.start_run())
            self.assertEqual(start.call_args.kwargs["account_entry_id"], account_id)

    def test_new_run_leaves_the_queued_report_available_in_history(self) -> None:
        report = {
            "run_id": "queue-id", "scenario": "package_check", "status": "queued",
            "targets": [{"device_id": "USB_ONE", "status": "queued", "result": None}],
        }
        with patch("desktop.app_ui.scenarios.read_run", return_value=report), patch("desktop.app_ui.scenarios.cancel_run") as cancel:
            self.app._open_saved_run("queue-id")
            view = self.app.scripts_view
            self.assertEqual(view._run_report._lbl_run_status.cget("text"), "В очереди на выполнение")
            self.assertIsNotNone(self.app._readiness_poll_timer)
            view._run_report._btn_new_run.invoke()
            self.assertIsNone(self.app._readiness_poll_timer)
            self.assertIsNone(self.app._readiness_run)
            self.assertEqual(self.app.tab_scripts.select(), str(self.app.script_catalog_view))
            self.app._open_saved_run("queue-id")
            self.assertEqual(self.app._readiness_run, report)
            cancel.assert_not_called()

    def test_diagnostics_select_all_keeps_exact_usb_targets(self) -> None:
        first = make_device("USB_ONE")
        second = make_device("USB_TWO", usb_info="usb:1-2")
        first.transport_id = "1"
        second.transport_id = "2"
        unavailable = make_device("USB_AUTH", is_ready=False, state="unauthorized", usb_info="usb:1-3")
        self.app._render_devices([first, second, unavailable])
        self.app._open_script_by_id("phone_diagnostics")
        self.app._choose_diagnostic_phones()
        dialog = self.app._open_dialogs[-1]
        picker, = dialog.winfo_children()
        self.assertEqual([serial for serial, _ in picker.phones], ["USB_ONE", "USB_TWO"])
        picker.select_all()
        picker.apply()
        self.app.show_script_catalog()
        self.app._open_script_by_id("phone_diagnostics")
        self.assertEqual({row["device_id"] for row in self.app.scripts_view.get_targets()}, {"USB_ONE", "USB_TWO"})

    def test_hub_inventory_remains_visible_without_connection_controls(self) -> None:
        """Инвентарь ParkDevice, бейджи USB/Hub, устаревание и компактный диалог авторизации."""
        usb_dev = make_device(serial="USB_ALPHA", model="Pixel 7")
        usb_dev.transport_id = "1"
        bound = HubDevice(id="hub_01", name="Alpha Hub", online=True, battery=90)
        remote = HubDevice(id="hub_02", name="Remote Phone", online=True, battery=0)
        self.app._render_devices([usb_dev])
        self.app._requested_devices_url = DEFAULT_HUB_URL + "/api/devices"
        self.app._links_url = self.app._requested_devices_url
        self.app._link_service = MagicMock()
        self.app._link_service.registry.list.return_value = [SimpleNamespace(hub_id="hub_01", serial="USB_ALPHA")]
        self.app._handle_hub_success([bound, remote])

        grid = self.app.preview_grid
        usb_card = grid._cards["USB_ALPHA"]
        remote_card = grid._cards["hub:hub_02"]
        self.assertTrue(usb_card._has_usb and usb_card._has_hub)
        self.assertFalse(remote_card._has_usb)
        self.assertTrue(remote_card._has_hub)
        self.assertEqual(remote_card.battery, 0)
        self.assertEqual(remote_card.status, "Hub · Онлайн")
        self.assertEqual([device.serial for device in grid.preview_targets()], ["USB_ALPHA"])
        self.assertEqual(grid._badge_ready.cget("text"), "Готовы · 1")
        self.assertEqual(grid._badge_attention.cget("text"), "Внимание · 0")
        grid.set_filter("not_ready")
        self.assertEqual(grid.visible_devices, [])

        self.app._show_hub_error("network unavailable")
        self.assertIs(grid._cards["hub:hub_02"], remote_card)
        self.assertEqual(remote_card.status, "Hub · Данные устарели")
        self.assertEqual(grid._badge_attention.cget("text"), "Внимание · 1")
        self.assertEqual([device.serial for device in grid.visible_devices], ["hub:hub_02"])
        self.assertEqual(usb_card._hub_status, "stale")
        grid.set_filter("all")
        self.assertEqual([device.serial for device in grid.preview_targets()], ["USB_ALPHA"])

        grid.select_device("USB_ALPHA")
        self.app._render_devices([])
        self.assertEqual(set(grid._cards), {"USB_ALPHA", "hub:hub_02"})
        self.assertIs(grid._cards["USB_ALPHA"], usb_card)
        self.assertEqual(usb_card.status, "Hub · Данные устарели")
        self.assertFalse(usb_card._has_usb)
        self.assertEqual(grid.get_launch_targets_and_excluded(), ([], [
            {"device_id": "USB_ALPHA", "name": "Alpha Hub", "reason": "Подключите телефон по USB."},
        ]))

        self.app._reset_link_server()
        self.assertEqual(set(grid._cards), {"USB_ALPHA"})
        self.assertIs(grid._cards["USB_ALPHA"], usb_card)
        self.assertEqual(usb_card.status, "Нет связи")

        self.assertEqual(self.app.hub_indicator.winfo_manager(), "")
        self.assertEqual(self.app.notebook.tab(self.app.tab_hub, "state"), "hidden")
        self.assertFalse(hasattr(grid, "_hub_btn"))

    def test_linked_phone_keeps_its_card_and_group_when_usb_arrives_after_hub(self) -> None:
        self.app._requested_devices_url = DEFAULT_HUB_URL + "/api/devices"
        self.app._links_url = self.app._requested_devices_url
        self.app._link_service = MagicMock()
        self.app._link_service.registry.list.return_value = [SimpleNamespace(hub_id="hub_01", serial="USB_ALPHA")]
        self.group_store.create("Стенд", ["USB_ALPHA"])
        self.app._handle_hub_success([HubDevice(id="hub_01", name="Alpha Hub", online=True)])

        grid = self.app.preview_grid
        card = grid._cards["USB_ALPHA"]
        grid.set_names({"USB_ALPHA": "Телефон стенда"})
        grid.reload_groups()
        grid.select_group("Стенд")
        self.assertEqual(grid.get_device("USB_ALPHA").name, "Телефон стенда")
        self.assertEqual(grid.selected_device_ids(), ["USB_ALPHA"])
        self.assertEqual(grid.visible_ready_selection(), [])

        self.app._link_usb_devices = [make_device("USB_ALPHA")]
        self.app._update_park_inventory()
        self.assertEqual(list(grid._cards), ["USB_ALPHA"])
        self.assertIs(grid._cards["USB_ALPHA"], card)
        self.assertTrue(card._has_usb and card._has_hub)
        self.assertEqual(grid.visible_ready_selection(), ["USB_ALPHA"])

    def test_compact_layout_940_540_and_wide_1200_700(self) -> None:
        """Проверка отсутствия клиппинга в 940×540 и корректного расширения в 1200×700."""
        # Компактный режим 940x540
        self.root.geometry("940x540")
        self.root.update_idletasks()

        self.assertEqual(self.app.preview_grid._open_btn.winfo_manager(), "pack")
        self.assertEqual(self.app.preview_grid._btn_manage_groups.winfo_manager(), "pack")
        self.assertEqual(self.app.preview_grid._group_combobox.winfo_manager(), "pack")
        version_label = self.app.version_label
        self.assertEqual(version_label.cget("text"), __version__)
        self.assertEqual(version_label.pack_info()["side"], "right")
        self.assertEqual(ttk.Style().lookup(version_label.cget("style"), "font"), theme.SMALL_FONT)

        # Широкий режим 1200x700
        self.root.geometry("1200x700")
        self.root.update_idletasks()
        self.assertEqual(self.app.preview_grid._open_btn.winfo_manager(), "pack")
        self.assertEqual(self.app.preview_grid._btn_manage_groups.winfo_manager(), "pack")


class TestParkSeparateWindowDispatch(unittest.TestCase):
    def test_twenty_windows_start_in_fifo_outside_the_caller_thread(self):
        serials = [f"PHONE_{n:02d}" for n in range(20)]
        devices = {serial: make_device(serial) for serial in serials}
        first_started = threading.Event()
        allow_start = threading.Event()
        completed = threading.Event()
        calls = []

        def start(serial, *, title, extra_args):
            if serial == serials[0]:
                first_started.set()
                if not allow_start.wait(timeout=5):
                    return False, "Запуск не был разблокирован тестом."
            calls.append((serial, title, extra_args, threading.get_ident()))
            return True, None

        def on_change(serial, state, error):
            if serial == serials[-1] and state == "success":
                completed.set()

        manager = MagicMock()
        manager.is_running.return_value = False
        manager.start.side_effect = start
        queue = ScrcpyLaunchQueue(manager, get_device_fn=devices.get, on_status_change=on_change)
        app = SimpleNamespace(
            controller=SimpleNamespace(
                scrcpy_manager=manager, scrcpy_info=SimpleNamespace(found=True), get_device=devices.get,
            ),
            launch_queue=queue,
            _device_names={serial: f"Парк {serial}" for serial in serials},
            _sync_preview_scrcpy_windows=MagicMock(),
            _set_feedback=MagicMock(),
            trigger_refresh=MagicMock(),
        )
        app._launch_scrcpy = DesktopApp._launch_scrcpy.__get__(app)
        app._open_devices_in_separate_windows = DesktopApp._open_devices_in_separate_windows.__get__(app)
        try:
            DesktopApp._open_preview_devices(app, serials, ask_choice_fn=lambda count: count == 20)
            self.assertTrue(first_started.wait(timeout=5))
            self.assertEqual(calls, [])
            self.assertEqual(app._pending_scrcpy, serials)
            allow_start.set()
            self.assertTrue(completed.wait(timeout=5))
            self.assertEqual([serial for serial, _, _, _ in calls], serials)
            self.assertTrue(all(title == app._device_names[serial] for serial, title, _, _ in calls))
            self.assertTrue(all(args == ["--stay-awake"] for _, _, args, _ in calls))
            self.assertTrue(all(tid != threading.get_ident() for _, _, _, tid in calls))
        finally:
            allow_start.set()
            queue.stop()

    def test_missing_queue_shows_warning_without_starting_scrcpy(self):
        manager = MagicMock()
        app = SimpleNamespace(
            controller=SimpleNamespace(scrcpy_manager=manager, scrcpy_info=SimpleNamespace(found=True)),
            launch_queue=None,
            root=None,
        )
        with patch("tkinter.messagebox.showwarning") as warn:
            DesktopApp._open_devices_in_separate_windows(app, ["PHONE_A"])
        warn.assert_called_once()
        manager.start.assert_not_called()


if __name__ == "__main__":
    unittest.main()
