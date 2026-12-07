"""Тесты интерфейса DesktopApp (с поддержкой headless-окружений)."""

from __future__ import annotations

from dataclasses import replace
import gc
import json
import os
import threading
import time
import tkinter as tk
from tkinter import ttk
from unittest.mock import MagicMock, patch
from zipfile import ZipFile

import pytest

from desktop.adb_client import DeviceInfo
from desktop.binaries import BinaryInfo
from desktop.controller import AppController
from desktop.hub_client import HubDevice
from desktop.hub_connection_settings import MacOSKeychain
from desktop.run_store import RunStore
from desktop.ui import DesktopApp


_CAN_INIT_TK: bool | None = None


def can_init_tk() -> bool:
    """Проверяет возможность создания реального Tk окна в текущем окружении."""
    global _CAN_INIT_TK
    if _CAN_INIT_TK is None:
        try:
            root = tk.Tk()
            root.destroy()
            _CAN_INIT_TK = True
        except Exception:
            _CAN_INIT_TK = False
    return _CAN_INIT_TK


@pytest.fixture
def tk_root(tmp_path, monkeypatch):
    """Фикстура Tk корня для сред с дисплеем."""
    if not can_init_tk():
        pytest.skip("Графический дисплей недоступен в текущей среде (headless)")
    monkeypatch.setattr("desktop.hub_connection_settings.get_default_storage_dir", lambda: tmp_path)
    keychain = MagicMock(spec=MacOSKeychain)
    keychain.read.return_value = None
    monkeypatch.setattr("desktop.hub_connection_settings.MacOSKeychain", lambda: keychain)
    monkeypatch.setattr("desktop.ui.get_default_storage_dir", lambda: tmp_path)
    monkeypatch.setattr("desktop.device_groups.get_default_storage_dir", lambda: tmp_path)
    root = tk.Tk()
    root.withdraw()  # Скрываем окно, чтобы не мешать
    yield root
    try:
        root.destroy()
    except tk.TclError:
        pass
    gc.collect()  # Освобождаем циклические ссылки виджетов в главном потоке Tk.


def test_ui_initialization_and_rendering(tk_root):
    """Тестирование инициализации DesktopApp и отрисовки элементов интерфейса."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            assert app.root == tk_root
            assert "DroidHub" in tk_root.title()
            assert app.auto_refresh_var.get() is True

            # Тестируем рендеринг устройств
            dev1 = DeviceInfo(
                serial="USB_PHONE",
                state="device",
                state_display="Готов к работе",
                is_network=False,
                connection_type="USB",
                is_ready=True,
                model="Pixel_8a",
                usb_info="1-1",
            )
            dev2 = DeviceInfo(
                serial="UNAUTH_PHONE",
                state="unauthorized",
                state_display="Не авторизован",
                is_network=False,
                connection_type="USB",
                is_ready=False,
                model="Xiaomi",
            )

            app._render_devices([dev1, dev2])
            assert app.summary_label.cget("text") == (
                "В списке ADB: 2 (USB: 1, по сети: 0, прочие: 1) | Окон scrcpy: 0"
            )
            assert app.usb_diagnostics_label.cget("text") == (
                "USB · Готовы 1 · Ждут авторизации 1 · Офлайн 0 · Неоднозначные записи 0"
            )

            items = app.tree.get_children()
            assert len(items) == 2

            # Проверяем переключение чекбокса
            app._toggle_check(items[0])
            assert "USB_PHONE" in app.checked_serials
            assert app.tree.item(items[0], "text") == "[✓]"

            app._toggle_check(items[0])
            assert "USB_PHONE" not in app.checked_serials
            assert app.tree.item(items[0], "text") == "[ ]"

            app.checked_serials.add(dev1.serial)
            app.tree.selection_set(items[0])
            app._show_refresh_error("ошибка ADB")
            assert app.usb_diagnostics_label.cget("text") == "USB · Ошибка чтения списка ADB"
            assert not app.tree.get_children()
            assert not app.checked_serials
            assert str(app.btn_retry_failed.cget("state")) == "disabled"
            app._render_devices([dev1])
            assert len(app.tree.get_children()) == 1
            ctrl.adb_info = BinaryInfo(name="adb", found=False)
            app._show_refresh_error("ADB не найден")
            assert app.usb_diagnostics_label.cget("text") == "USB · ADB не найден"
            app._render_devices([])
            assert app.usb_diagnostics_label.cget("text") == "USB · ADB пока не видит устройств"

            # Закрытие
            app.on_close()


def test_ui_start_selected_usb_handling(tk_root):
    """Проверка вызова запуска для отмеченных чекбоксами устройств."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            ctrl.start_selected_usb_devices = MagicMock(return_value=(1, ["Запущено окно для Pixel"]))

            app = DesktopApp(tk_root, controller=ctrl)
            app.checked_serials = {"USB_PHONE_1"}

            app.start_selected_usb()
            assert app.launch_queue.get_feedback("USB_PHONE_1") is not None
            app.on_close()


def test_ui_start_selected_usb_fallback_selection_no_mutation(tk_root):
    """Проверка, что fallback на выделенную строку не мутирует checked_serials (issue #3)."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            ctrl.start_selected_usb_devices = MagicMock(return_value=(1, ["Запущено окно"]))

            app = DesktopApp(tk_root, controller=ctrl)
            dev = DeviceInfo(
                serial="USB_SEL_ONLY",
                state="device",
                state_display="Готов к работе",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )
            app._render_devices([dev])
            items = app.tree.get_children()
            assert len(items) == 1
            app.tree.selection_set(items[0])

            # Чекбоксы не отмечены
            assert len(app.checked_serials) == 0

            # Запуск для выделенного устройства
            app.start_selected_usb()

            # Устройство передано в очередь запуска
            assert app.launch_queue.get_feedback("USB_SEL_ONLY") is not None

            # КРИТИЧНО: checked_serials НЕ должен мутировать!
            assert len(app.checked_serials) == 0
            assert app.tree.item(items[0], "text") == "[ ]"

            app.on_close()


def test_ui_double_click_heading_and_empty_space_ignored(tk_root):
    """Проверка игнорирования двойных кликов по заголовку и пустой области (issue #4)."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            ctrl.start_device_scrcpy = MagicMock(return_value=(True, None))
            ctrl.stop_device_scrcpy = MagicMock(return_value=(True, None))

            app = DesktopApp(tk_root, controller=ctrl)
            dev = DeviceInfo(
                serial="DEV_CLICK",
                state="device",
                state_display="Готов к работе",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )
            app._render_devices([dev])
            items = app.tree.get_children()
            app.tree.selection_set(items[0])

            # 1. Клик по заголовку
            event_heading = MagicMock()
            event_heading.x = 10
            event_heading.y = 10
            app.tree.identify_row = MagicMock(return_value="")
            app.tree.identify_region = MagicMock(return_value="heading")

            app._on_tree_double_click(event_heading)
            assert app.launch_queue.get_queued_serials() == []

            # 2. Клик по пустой области ниже строк
            app.tree.identify_row = MagicMock(return_value="")
            app.tree.identify_region = MagicMock(return_value="nothing")

            app._on_tree_double_click(event_heading)
            assert app.launch_queue.get_queued_serials() == []

            # 3. Клик по строке устройства
            app.tree.identify_row = MagicMock(return_value=items[0])
            app.tree.identify_region = MagicMock(return_value="cell")

            app._on_tree_double_click(event_heading)
            assert app.launch_queue.get_feedback("DEV_CLICK") is not None

            app.on_close()


def test_ui_guard_against_tcl_error_when_closing(tk_root):
    """Проверка защиты от TclError при отрисовке закрывающегося окна (issue #5)."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            # Симулируем флаг закрытия
            app._is_closing = True

            # Вызовы должны безопасно прерываться без исключений
            app._render_devices([])
            app._show_refresh_error("test error")

            # Симулируем уничтоженное окно
            app._is_closing = False
            app.root = MagicMock()
            app.root.winfo_exists.return_value = False

            app._render_devices([])
            app._show_refresh_error("test error")

            ctrl.shutdown()
            app.root = tk_root
            app.on_close()


def test_ui_hub_tab_and_widgets(tk_root):
    """Проверка наличия вкладки удалённого сервера DroidHub и её элементов управления."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            # Проверяем вкладки
            tabs = [app.notebook.tab(i, "text") for i in range(app.notebook.index("end"))]
            assert any("USB" in t for t in tabs)
            assert any("Удалённый сервер" in t for t in tabs)
            assert app.notebook.select() == str(app.park_view)

            # Поля ввода
            assert app.hub_url_entry is not None
            assert app.hub_token_entry is not None
            # Поле токена замаскировано
            assert app.hub_token_entry.cget("show") == "*"

            app.hub_token_entry.insert(0, "previous-token")
            with patch.object(app.hub_token_entry, "clipboard_get", return_value="  copied-token\n"):
                app.btn_hub_paste.invoke()
            assert app.hub_token_entry.get() == "copied-token"

            # Кнопка подключения
            assert app.btn_hub_connect.cget("text") == "Подключить и обновить"

            # Таблица устройств хаба
            columns = app.hub_tree.cget("columns")
            assert "name" in columns
            assert "online" in columns
            assert "battery" in columns
            assert "temperature" in columns
            assert "screen" in columns

            # Проверяем заголовки
            assert app.hub_tree.heading("name")["text"] == "Имя устройства"
            assert app.hub_tree.heading("online")["text"] == "Онлайн"
            assert app.hub_tree.heading("battery")["text"] == "Заряд"
            assert app.hub_tree.heading("temperature")["text"] == "Температура"
            assert app.hub_tree.heading("screen")["text"] == "Экран"

            # При запуске запросы не выполняются без действия пользователя
            assert len(app.hub_tree.get_children()) == 0

            app.on_close()


def test_ui_hub_validation_empty_inputs(tk_root):
    """Проверка валидации: при пустом URL или токене отображается безопасное сообщение."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            ctrl.fetch_hub_devices_async = MagicMock()
            app = DesktopApp(tk_root, controller=ctrl)

            # 1. Пустые оба поля
            app.hub_url_entry.delete(0, tk.END)
            app.trigger_hub_refresh()
            ctrl.fetch_hub_devices_async.assert_not_called()
            assert "Укажите URL" in app.hub_status_msg_label.cget("text")

            # 2. Указан URL, пустой токен
            app.hub_url_entry.insert(0, "https://hub.local")
            app.trigger_hub_refresh()
            ctrl.fetch_hub_devices_async.assert_not_called()
            assert "Укажите токен" in app.hub_status_msg_label.cget("text")

            app.on_close()


def test_ui_hub_trigger_refresh_calls_async_and_disables_button(tk_root):
    """Проверка запуска фонового запроса при нажатии кнопки и блокировки кнопки на время запроса."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            ctrl.fetch_hub_devices_async = MagicMock(return_value=1)

            app = DesktopApp(tk_root, controller=ctrl)
            app.hub_url_entry.delete(0, tk.END)
            app.hub_url_entry.insert(0, "https://hub.example.com")
            app.hub_token_entry.insert(0, "my-secret-token")

            app.trigger_hub_refresh()

            ctrl.fetch_hub_devices_async.assert_called_once_with(
                base_url="https://hub.example.com",
                token="my-secret-token",
                result_queue=app._hub_queue,
                request_id=app._current_hub_request_id,
            )
            assert str(app.btn_hub_connect.cget("state")) == "disabled"
            assert "Подключение к серверу" in app.hub_status_msg_label.cget("text")

            app.on_close()


def test_ui_hub_queue_poll_success_renders_devices(tk_root):
    """Проверка потокобезопасного обновления UI через очередь с правильным отображением полей."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            dev1 = HubDevice(
                id="dev1",
                name="Pixel 7 Pro",
                online=True,
                battery=85,
                temperature=33.2,
                screen_on=True,
                charging=True,
            )
            dev2 = HubDevice(
                id="dev2",
                name="Pixel 6",
                online=False,
                battery=None,
                temperature=None,
                screen_on=None,
                charging=None,
            )

            app._current_hub_request_id = 42
            app.btn_hub_connect.config(state="disabled")

            # Помещаем результат в очередь
            app._hub_queue.put((42, [dev1, dev2], None))

            # Опрашиваем очередь в главном потоке
            app._poll_hub_queue()

            # Кнопка разблокирована
            assert str(app.btn_hub_connect.cget("state")) == "normal"

            # Таблица отрисована
            items = app.hub_tree.get_children()
            assert len(items) == 2

            vals1 = app.hub_tree.item(items[0], "values")
            assert vals1[0] == "Pixel 7 Pro"
            assert "Онлайн" in str(vals1[1])
            assert "85%" in str(vals1[2]) and "зарядка" in str(vals1[2])
            assert "33.2" in str(vals1[3])
            assert vals1[4] == "Включен"

            vals2 = app.hub_tree.item(items[1], "values")
            assert vals2[0] == "Pixel 6"
            assert "Офлайн" in str(vals2[1])
            assert vals2[2] == "—"
            assert vals2[3] == "—"
            assert vals2[4] == "—"

            assert "Всего устройств на сервере: 2" in app.hub_summary_label.cget("text")
            assert "Данные обновлены" in app.hub_status_msg_label.cget("text")

            app.on_close()


def test_ui_hub_queue_ignores_stale_results(tk_root):
    """Результаты устаревших запросов не отображаются в интерфейсе."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            stale_dev = HubDevice(id="stale_id", name="Stale Device", online=True)
            # В очереди результат запроса #1, но актуальный запрос уже #2
            app._current_hub_request_id = 2
            app._hub_queue.put((1, [stale_dev], None))

            app._poll_hub_queue()

            # В таблице ничего не появилось
            assert len(app.hub_tree.get_children()) == 0

            app.on_close()


def test_ui_hub_queue_ignores_when_closing(tk_root):
    """При закрытии окна очередь безопасно игнорирует входящие данные."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            app._is_closing = True
            app._hub_queue.put((1, [HubDevice(id="d", name="D")], None))

            # Вызов не должен вызывать исключений
            app._poll_hub_queue()
            assert len(app.hub_tree.get_children()) == 0

            app.on_close()


def test_ui_hub_error_does_not_break_usb(tk_root):
    """Сбой удалённого сервера отображает безопасную ошибку и не ломает список и работу USB."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            # Рендерим USB устройство
            usb_dev = DeviceInfo(
                serial="USB_DEV",
                state="device",
                state_display="Готов к работе",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )
            app._render_devices([usb_dev])
            assert len(app.tree.get_children()) == 1

            # Симулируем ошибку хаба
            app._current_hub_request_id = 5
            app._hub_queue.put((5, [], "Сервер DroidHub временно недоступен (HTTP 503)"))

            app._poll_hub_queue()

            # Ошибка отображается на вкладке хаба
            assert "HTTP 503" in app.hub_status_msg_label.cget("text")
            assert "ошибка" in app.hub_summary_label.cget("text")

            # Список USB устройств остался нетронутым!
            assert len(app.tree.get_children()) == 1
            assert "Готов" in app.status_msg_label.cget("text")

            app.on_close()


def test_ui_hub_error_marks_previous_devices_stale(tk_root):
    """Ошибка подключения помечает предыдущий снимок Hub как устаревший."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            # 1. Успешный рендеринг устройств
            prev_dev = HubDevice(id="dev_prev", name="Pixel Prev", online=True, battery=90)
            app._render_hub_devices([prev_dev])
            assert len(app.hub_tree.get_children()) == 1

            # 2. Появление ошибки сервера (например, 401 Unauthorized)
            app._show_hub_error("Ошибка авторизации: 401 Unauthorized")

            rows = app.hub_tree.get_children()
            assert len(rows) == 1
            assert "stale" in app.hub_tree.item(rows[0], "tags")
            assert "401 Unauthorized" in app.hub_status_msg_label.cget("text")
            assert "Данные устарели" in app.hub_summary_label.cget("text")
            assert str(app.btn_hub_connect.cget("state")) == "normal"

            app.on_close()


def test_ui_variable_lifecycle_and_del_safety(tk_root):
    """Проверка корректной очистки tkinter Variable при закрытии и безопасности вызова __del__."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)
            var = app.auto_refresh_var
            assert var._tk is not None

            # Закрываем приложение
            app.on_close()

            # Ссылка _tk обнулена при очистке
            assert var._tk is None

            # __del__ должен безопасно отрабатывать без RuntimeError даже в фоновом потоке
            del_error = None

            def bg_cleaner():
                nonlocal del_error
                try:
                    var.__del__()
                except Exception as exc:
                    del_error = exc

            thread = threading.Thread(target=bg_cleaner)
            thread.start()
            thread.join()

            assert del_error is None


def test_ui_device_queue_thread_safe_poll(tk_root):
    """Проверка потокобезопасного обновления устройств USB через очередь _device_queue в главном потоке."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            ctrl.refresh_devices_async = MagicMock()
            app = DesktopApp(tk_root, controller=ctrl)

            dev = DeviceInfo(
                serial="QUEUE_DEV",
                state="device",
                state_display="Готов к работе",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )

            # Передаем результат через очередь
            app._device_queue.put(("success", [dev]))
            app._poll_device_queue()

            items = app.tree.get_children()
            assert len(items) == 1
            assert app.tree.item(items[0], "values")[0] == "QUEUE_DEV"

            # Передаем ошибку через очередь
            app._device_queue.put(("error", "Кабель USB отключен"))
            app._poll_device_queue()
            assert "Кабель USB отключен" in app.status_msg_label.cget("text")

            app.on_close()


def test_park_opens_usb_screen_and_retains_disconnected_device(tk_root):
    controller = AppController()
    device = DeviceInfo(
        serial="PARK_PHONE", state="device", state_display="Готов",
        is_network=False, connection_type="USB", is_ready=True,
        usb_info="usb:1", model="Test Phone",
    )
    with patch.object(controller, "refresh_devices_async"), patch.object(
        controller, "get_device", return_value=device,
    ):
        app = DesktopApp(tk_root, controller=controller)
        app._render_devices([device])
        assert app.park_view.get_device(device.serial).status == "Готов · USB"

        with patch.object(app.inspector_panel, "set_devices") as set_devices:
            app.park_view.on_open_screen(device.serial)
            set_devices.assert_called_once_with(
                [(device.serial, None)], usb_connections={device.serial: ("ready", None, None)},
            )
        assert app.notebook.select() == str(app.inspector_panel)
        app._close_inspector()
        assert app.notebook.select() == str(app.park_view)

        app._render_devices([])
        assert app.park_view.get_device(device.serial).status == "Нет связи"
        app.on_close()


def test_park_card_keeps_actions_on_the_selected_phone(tk_root, tmp_path, monkeypatch):
    adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")
    monkeypatch.setattr("desktop.controller.find_adb", lambda _path=None: adb)
    monkeypatch.setattr("desktop.controller.find_scrcpy", lambda _path=None: scrcpy)
    controller = AppController()
    monkeypatch.setattr(controller, "refresh_devices_async", MagicMock())
    devices = [
        DeviceInfo(
            serial=serial, state="device", state_display="Готов", is_network=False,
            connection_type="USB", is_ready=True, usb_info="usb:1", model=serial,
            transport_id=str(index), adb_server_instance="a" * 64,
        )
        for index, serial in enumerate(("PHONE_A", "PHONE_B"), 1)
    ]
    app = DesktopApp(tk_root, controller=controller)
    app._render_devices(devices)
    app.park_view.select_all_visible()
    app.park_view.tree.focus("PHONE_B")
    app.park_view.tree.selection_set("PHONE_B")
    app._refresh_phone_card()
    assert app.phone_card.is_check_enabled()
    assert app.phone_card.get_battery_text() == "—"
    assert app.phone_card._lbl_tools.cget("text") == "ADB найден · scrcpy найден"

    with patch("tkinter.simpledialog.askstring", return_value="Стенд Б"):
        assert app.phone_card.trigger_rename()
    assert app.park_view.get_device("PHONE_B").name == "Стенд Б"
    assert app._device_aliases.list_aliases() == {"PHONE_B": "Стенд Б"}
    assert (tmp_path / "device-aliases.json").is_file()

    with patch.object(app, "_preview_support_report") as report:
        assert app.phone_card.trigger_diagnostics()
        report.assert_called_once_with(parent=tk_root, serial="PHONE_B")
    assert app.phone_card.trigger_check()
    app._on_preview_tab_changed(None)
    assert [target["device_id"] for target in app.scripts_view.get_targets()] == ["PHONE_B"]
    assert not app.scripts_view.is_scope_confirmed()
    assert set(app.park_view.visible_selected_device_ids()) == {"PHONE_A", "PHONE_B"}

    app.scripts_view.confirm_scope()
    assert app.scripts_view.is_scope_confirmed()
    app._render_devices([devices[0], replace(devices[1], transport_id=None)])
    assert not app.phone_card.is_check_enabled()
    assert "ADB не выдал идентификатор USB-сессии" in app.phone_card.get_reason_text()
    assert not app.scripts_view.is_scope_confirmed()
    assert not app.scripts_view.get_targets()
    assert "ADB не выдал идентификатор USB-сессии" in app.scripts_view.get_excluded_targets()[0]["reason"]

    app._render_devices([devices[0], replace(devices[1], transport_id=devices[0].transport_id)])
    ready, excluded = app.park_view.get_launch_targets_and_excluded()
    assert not ready
    assert {row["device_id"] for row in excluded} == {"PHONE_A", "PHONE_B"}
    assert all("один идентификатор сессии" in row["reason"] for row in excluded)
    app._render_devices(devices)
    assert app.phone_card.is_check_enabled()
    assert not app.scripts_view.get_targets()

    app.notebook.select(app.park_view)
    app._phone_batteries["PHONE_B"] = (72, time.monotonic())
    app._render_devices(devices)
    assert app.phone_card.get_battery_text() == "72%"
    devices = [replace(device, adb_server_instance="b" * 64) for device in devices]
    app._render_devices(devices)
    assert app.phone_card.is_check_enabled()
    assert app.phone_card.get_battery_text() == "72% · старые данные"
    app._phone_batteries["PHONE_B"] = (72, time.monotonic())
    app._render_devices(devices[:1])
    assert app.phone_card.get_device_id() == "PHONE_B"
    assert not app.phone_card.is_open_screen_enabled()
    assert app.phone_card.get_battery_text() == "72% · старые данные"
    app._render_devices(devices)
    assert app.phone_card.is_open_screen_enabled()
    assert app.phone_card.get_battery_text() == "72% · старые данные"
    app._render_devices(devices + [devices[1]])
    assert not app.phone_card.is_check_enabled()
    assert app.phone_card.get_usb_text() == "Неоднозначная запись ADB"

    with patch("tkinter.simpledialog.askstring", return_value=""):
        assert app.phone_card.trigger_rename()
    assert app.park_view.get_device("PHONE_B").name is None
    assert app._device_aliases.list_aliases() == {}
    app.on_close()


def _usb_scenario_inline(probe):
    from desktop.readiness_runtime import create_usb_runner

    def start(path, serials, *, adb_path, **options):
        with RunStore(str(path)) as store:
            runner = create_usb_runner(path, store, lambda: probe)
            try:
                run_id = runner.start(serials, **options)
                runner.wait()
                return run_id
            finally:
                runner.close()

    return start


def _stub_full_diagnostic_readings(probe):
    probe.boot_status = MagicMock(return_value={"completed": True})
    probe.storage_info = MagicMock(return_value={"free_bytes": 1024, "total_bytes": 2048})
    probe.memory_info = MagicMock(return_value={"available_bytes": 1024, "total_bytes": 2048})
    probe.network_summary = MagicMock(return_value={"transport": None})
    probe.hardware_features = MagicMock(return_value={
        "declared": dict.fromkeys(("camera", "microphone", "speakers", "wifi", "bluetooth", "touchscreen"), True),
    })


def test_scripts_from_park_records_partial_run_and_retries_only_failed_phone(tk_root, tmp_path):
    controller = AppController()
    instance = "1" * 64
    devices = [
        DeviceInfo(
            serial=serial, state="device", state_display="Готов", is_network=False,
            connection_type="USB", is_ready=True, usb_info=f"1-{index}", model=serial, transport_id=str(index),
            adb_server_instance=instance,
        )
        for index, serial in enumerate(("ALPHA", "BETA"), 1)
    ]
    battery = {"1": 80, "2": 10}
    calls = []

    def fake_adb(argv, **kwargs):
        from subprocess import CompletedProcess

        args = argv[1:]
        if args == ["devices", "-l"]:
            output = "List of devices attached\nALPHA device usb:1-1 transport_id:1\nBETA device usb:1-2 transport_id:2\n"
        else:
            assert args[:1] == ["-t"]
            calls.append(args[1])
            output = "14\n" if args[3] == "getprop" else f"  level: {battery[args[1]]}\n"
        return CompletedProcess(argv, 0, output, "")

    def await_run(app):
        deadline = time.monotonic() + 4
        while app._readiness_poll_timer is not None and time.monotonic() < deadline:
            tk_root.after_cancel(app._readiness_poll_timer)
            if app._readiness_start is not None:
                app._finish_readiness_start()
            else:
                app._poll_readiness(app._readiness_run["run_id"])
            time.sleep(0.01)
        assert app._readiness_poll_timer is None
        return app._readiness_run

    from desktop.readiness_usb_probe import USBReadinessProbe

    probe = USBReadinessProbe("adb", fake_adb)
    _stub_full_diagnostic_readings(probe)
    probe.frame_size = MagicMock(return_value=(32, 48))
    with patch.object(controller, "refresh_devices_async"), patch(
        "desktop.ui.get_default_storage_dir", return_value=tmp_path,
    ), patch("desktop.app_ui.scenarios.start_run", _usb_scenario_inline(probe)), patch(
        "tkinter.messagebox.showerror", side_effect=AssertionError,
    ):
        app = DesktopApp(tk_root, controller=controller)
        app._render_devices(devices)
        app.park_view.select_all_visible()
        app.park_view.run_script_for_selected()
        excluded = [{"device_id": "GAMMA", "reason": "Ожидает разрешения USB"}]
        app._sync_script_targets(["ALPHA", "BETA"], excluded=excluded)
        assert app.notebook.select() == str(app.tab_scripts)
        assert app.tab_scripts.select() == str(app.scripts_view)
        assert not app.scripts_view.start_run()
        from dataclasses import replace

        app.scripts_view.confirm_scope()
        app._render_devices([replace(devices[0], transport_id="3"), devices[1]])
        assert not app.scripts_view.is_scope_confirmed()
        assert not app.scripts_view.start_run()
        app._render_devices(devices)
        app.scripts_view.confirm_scope()
        app._render_devices([replace(device, adb_server_instance="2" * 64) for device in devices])
        assert not app.scripts_view.is_scope_confirmed()
        assert not app.scripts_view.start_run()
        app._render_devices(devices)
        app.scripts_view.confirm_scope()
        assert app.scripts_view.start_run()
        first = await_run(app)
        assert first["status"] == "partial"
        assert first["transport_ids"] == {"ALPHA": "1", "BETA": "2"}
        assert first["execution_plan"] == {"route": "usb", "excluded": excluded, "adb_server_instance": instance}
        assert "GAMMA — Ожидает разрешения USB" in app.scripts_view._run_report._lbl_run_exclusions.cget("text")
        assert app.scripts_view.is_partial_summary_visible()
        assert [row["status"] for row in first["targets"]] == ["succeeded", "failed"]
        assert first["targets"][1]["result"]["code"] == "BATTERY_LOW"
        assert calls.count("1") == calls.count("2") == 2

        battery["2"] = 70
        app.scripts_view.retry_target("BETA")
        retry = await_run(app)
        assert retry["parent_run_id"] == first["run_id"]
        assert retry["execution_plan"] == {"route": "usb", "excluded": [], "adb_server_instance": instance}
        assert retry["status"] == "succeeded"
        assert [row["device_id"] for row in retry["targets"]] == ["BETA"]
        assert calls.count("1") == 2
        assert calls.count("2") == 4
        app.on_close()

    with RunStore(str(tmp_path / "script-runs.sqlite3")) as store:
        assert store.get_run(first["run_id"]) == first
        assert store.get_run(retry["run_id"]) == retry


def test_full_diagnostics_from_group_keeps_threshold_and_retries_frame(tk_root, monkeypatch):
    from desktop.readiness_scenario import FULL_DIAGNOSTICS, INVALID_FRAME, ProbeError
    from desktop.support_report import build_support_report

    controller = AppController()
    monkeypatch.setattr(controller, "refresh_devices_async", MagicMock())
    devices = [
        DeviceInfo(
            serial=serial, state="device", state_display="Готов", is_network=False,
            connection_type="USB", is_ready=True, usb_info=f"usb:{index}", model=serial, transport_id=str(index),
        )
        for index, serial in enumerate(("ALPHA", "BETA"), 1)
    ]
    app = DesktopApp(tk_root, controller=controller)
    probe = MagicMock()
    probe.android_version.return_value = "13"
    probe.battery_details.return_value = {"level": 80, "health": "good", "temperature_c": 28, "charging": False}
    _stub_full_diagnostic_readings(probe)
    frames = {"ALPHA": [(32, 48)], "BETA": [ProbeError(INVALID_FRAME), (32, 48)]}

    def frame_size(serial, **_kwargs):
        value = frames[serial].pop(0)
        if isinstance(value, ProbeError):
            raise value
        return value

    probe.frame_size.side_effect = frame_size
    monkeypatch.setattr("desktop.app_ui.scenarios.start_run", _usb_scenario_inline(probe))
    monkeypatch.setattr("tkinter.messagebox.showerror", MagicMock(side_effect=AssertionError))
    app._render_devices(devices)
    app.park_view.select_all_visible()
    app.park_view.create_group_from_selected("Стенд")
    app.park_view.run_script_for_selected()
    app._on_preview_tab_changed(None)

    view = app.scripts_view
    view.confirm_scope()
    assert view.is_scope_confirmed()
    view._custom_params["min_battery"].set("35")
    assert not view.is_scope_confirmed()
    view.confirm_scope()
    control_option = view._custom_params["check_control"]
    assert not control_option.get()
    control_option.set(True)
    assert not view.is_scope_confirmed()
    control_option.set(False)
    view.confirm_scope()
    assert view.start_run()

    def await_run():
        deadline = time.monotonic() + 4
        while app._readiness_poll_timer is not None and time.monotonic() < deadline:
            tk_root.after_cancel(app._readiness_poll_timer)
            if app._readiness_start is not None:
                app._finish_readiness_start()
            else:
                app._poll_readiness(app._readiness_run["run_id"])
            time.sleep(0.01)
        assert app._readiness_poll_timer is None
        return app._readiness_run

    first = await_run()
    assert first["scenario"] == FULL_DIAGNOSTICS
    assert first["status"] == "partial"
    assert first["params"] == {"min_battery": 35, "check_control": False}
    steps = {step["id"]: step for step in first["targets"][0]["result"]["steps"]}
    assert steps["frame"]["width"] == 32
    assert steps["check_threshold"]["status"] == "succeeded"
    assert first["targets"][1]["result"]["code"] == INVALID_FRAME
    exported = build_support_report(setup=app._usb_setup_snapshot(), versions={}, run=first)
    assert exported["run"]["targets"][1]["result"]["code"] == INVALID_FRAME
    assert "BETA" not in json.dumps(exported)

    view.retry_target("BETA")
    retry = await_run()
    assert retry["parent_run_id"] == first["run_id"]
    assert retry["scenario"] == FULL_DIAGNOSTICS
    assert retry["params"] == first["params"]
    assert retry["status"] == "succeeded"
    assert [row["device_id"] for row in retry["targets"]] == ["BETA"]
    app.on_close()


def test_scripts_history_opens_saved_report_in_a_fresh_app(tk_root, tmp_path):
    path = tmp_path / "script-runs.sqlite3"
    with RunStore(str(path)) as store:
        run_id = store.create_run(
            scenario="readiness", request_id="previous-check", targets=["A", "B"],
            params={"min_battery": 25},
        )
        store.record_target(run_id, "A", {"status": "succeeded", "battery": 80})

    controller = AppController()
    with patch.object(controller, "refresh_devices_async"), patch(
        "desktop.ui.get_default_storage_dir", return_value=tmp_path,
    ):
        app = DesktopApp(tk_root, controller=controller)
        app.notebook.select(app.tab_scripts)
        app.tab_scripts.select(app.history_view)
        app._refresh_run_history()
        assert app.history_view.select_run(run_id)
        app.history_view.open_selected_run()
        assert app.tab_scripts.select() == str(app.scripts_view)
        assert app._readiness_run["status"] == "partial"
        assert app._readiness_run["targets"][1]["result"]["code"] == "RUN_INTERRUPTED"
        app.on_close()


def test_usb_setup_uses_current_inventory_and_exports_previewed_report(tk_root, tmp_path):
    controller = AppController()
    controller.adb_info = BinaryInfo(name="adb", found=True, path="/private/adb",
                                     version="Android Debug Bridge version 1.0.41")
    device = DeviceInfo(
        serial="PRIVATE_USB_SERIAL", state="unauthorized", state_display="Требуется доверие",
        is_network=False, connection_type="USB", is_ready=False, usb_info="1-2",
    )

    def contents(widget):
        for child in widget.winfo_children():
            yield child
            yield from contents(child)

    with patch.object(controller, "refresh_devices_async"):
        app = DesktopApp(tk_root, controller=controller)
        app.extra_menu.invoke("Настройка USB…")
        wizard = app._usb_setup_view
        assert wizard.get_current_status() == "checking"
        app._show_refresh_error("PRIVATE_ADB_ERROR")
        assert wizard.get_current_status() == "adb_error"
        app._render_devices([device])
        assert wizard.get_current_status() == "unauthorized"

        wizard.on_export()
        preview = app._open_dialogs[-1]
        assert preview.title() == "Предпросмотр диагностики"
        widgets = list(contents(preview))
        raw = next(widget for widget in widgets if isinstance(widget, tk.Text)).get("1.0", "end-1c")
        assert "PRIVATE_" not in raw
        assert json.loads(raw)["versions"]["desktop"] == app.version_label.cget("text")
        target = tmp_path / "diagnostics.zip"
        assert not target.exists()
        save = next(widget for widget in widgets
                    if isinstance(widget, ttk.Button) and widget.cget("text") == "Сохранить ZIP…")
        with patch("tkinter.filedialog.asksaveasfilename", return_value=str(target)):
            save.invoke()
        with ZipFile(target) as archive:
            assert archive.namelist() == ["diagnostics.json"]
            assert json.loads(archive.read("diagnostics.json")) == json.loads(raw)

        device.state = "device"
        device.is_ready = True
        app._render_devices([device])
        assert wizard.get_current_status() == "ready"
        assert wizard.trigger_done()
        assert app._usb_setup_window is None
        app.on_close()


def test_ui_root_destroy_event_cleans_up(tk_root):
    """Проверка срабатывания _cleanup при прямом уничтожении корневого окна через root.destroy()."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)
            var = app.auto_refresh_var
            assert var._tk is not None

            # Прямое уничтожение окна (минуя on_close)
            tk_root.destroy()

            # Обработчик <Destroy> должен был вызвать _cleanup() и обнулить _tk
            assert app._cleaned_up is True
            assert var._tk is None


def test_ui_tracks_dialog_until_the_dialog_is_destroyed(tk_root):
    controller = MagicMock(spec=AppController)
    controller.get_instructions.return_value = "USB"
    controller.adb_info = BinaryInfo(name="adb", found=False)
    controller.scrcpy_info = BinaryInfo(name="scrcpy", found=False)
    app = DesktopApp(tk_root, controller=controller)
    app.show_help_dialog()
    dialog = app._open_dialogs[0]

    dialog.winfo_children()[0].destroy()
    assert app._open_dialogs == [dialog]

    dialog.destroy()
    assert app._open_dialogs == []


def test_ui_link_context_uses_only_current_successful_hub_request(tk_root):
    controller = MagicMock(spec=AppController)
    controller.adb_info = BinaryInfo(name="adb", found=False)
    controller.scrcpy_info = BinaryInfo(name="scrcpy", found=False)
    controller.scrcpy_manager = MagicMock()
    controller.scrcpy_manager.get_active_serials.return_value = []
    service = MagicMock()

    def make_panel(master, *, on_back=None, on_links_changed=None):
        panel = ttk.Frame(master)
        panel.set_context = MagicMock()
        return panel

    with patch("desktop.ui.DeviceLinkPanel", side_effect=make_panel):
        app = DesktopApp(tk_root, controller=controller)

    set_context = app.link_panel.set_context
    app.hub_startup_var.set(False)
    app.hub_url_entry.delete(0, tk.END)
    app.hub_url_entry.insert(0, "https://one.example.com/farm/api")
    app.hub_token_entry.insert(0, "test-token")
    app.trigger_hub_refresh()
    hub_devices = [HubDevice(id="redmi", name="Redmi")]

    with patch("desktop.app_ui.hub.open_link_service", return_value=service) as open_service:
        app._hub_queue.put((app._current_hub_request_id, hub_devices, None))
        app._poll_hub_queue()
        open_service.assert_called_once_with("https://one.example.com:443/farm/api/devices")
        set_context.assert_called_with(service=service, local_devices=[], hub_devices=hub_devices)

        app.trigger_hub_refresh()
        stale_id = app._current_hub_request_id
        app.hub_url_entry.delete(0, tk.END)
        app.hub_url_entry.insert(0, "https://two.example.com")
        set_context.assert_called_with(service=None, local_devices=[], hub_devices=[])
        app._hub_queue.put((stale_id, hub_devices, None))
        app._poll_hub_queue()
        assert open_service.call_count == 1
        set_context.assert_called_with(service=None, local_devices=[], hub_devices=[])

    app.on_close()


def test_ui_hub_devices_additive_fields_and_legacy_fallback(tk_root):
    """Проверка аддитивных полей usb_screen_available/usb_battery_available/tailscale_available в HubDevice.extra."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            devs = [
                # 1. Оба доступны
                HubDevice(id="dev1", name="Dev Both", online=False, extra={"usb_screen_available": True, "tailscale_available": True}),
                # 2. Только USB экран доступен
                HubDevice(id="dev2", name="Dev USB Only", online=False, extra={"usb_screen_available": True, "tailscale_available": False}),
                # 3. Только Tailscale доступен
                HubDevice(id="dev3", name="Dev TS Only", online=False, extra={"usb_screen_available": False, "tailscale_available": True}),
                # 4. Оба недоступны
                HubDevice(id="dev4", name="Dev Offline", online=False, extra={"usb_screen_available": False, "tailscale_available": False}),
                # 5. Только батарея USB доступна
                HubDevice(id="dev5", name="Dev Battery", online=False, extra={"usb_battery_available": True, "usb_screen_available": False, "tailscale_available": False}),
                # 6. Legacy fallback: transport = 'usb'
                HubDevice(id="dev6", name="Dev Legacy USB", online=False, extra={"transport": "usb"}),
                # 7. Legacy fallback: transport = 'tailscale', online = True
                HubDevice(id="dev7", name="Dev Legacy TS", online=True, extra={"transport": "tailscale"}),
            ]

            app._render_hub_devices(devs)
            items = app.hub_tree.get_children()
            assert len(items) == 7

            vals = [app.hub_tree.item(item, "values") for item in items]

            # dev1: "USB, Tailscale", "● Онлайн"
            assert vals[0][0] == "Dev Both"
            assert vals[0][1] == "● Онлайн"
            assert vals[0][5] == "USB, Tailscale"

            # dev2: "USB", "● Онлайн"
            assert vals[1][0] == "Dev USB Only"
            assert vals[1][1] == "● Онлайн"
            assert vals[1][5] == "USB"

            # dev3: "Tailscale", "● Онлайн"
            assert vals[2][0] == "Dev TS Only"
            assert vals[2][1] == "● Онлайн"
            assert vals[2][5] == "Tailscale"

            # dev4: "Офлайн", "○ Офлайн"
            assert vals[3][0] == "Dev Offline"
            assert vals[3][1] == "○ Офлайн"
            assert vals[3][5] == "Офлайн"

            # dev5: USB-батарея делает устройство онлайн
            assert vals[4][0] == "Dev Battery"
            assert vals[4][1] == "● Онлайн"
            assert vals[4][5] == "Офлайн"

            # dev6: legacy USB
            assert vals[5][0] == "Dev Legacy USB"
            assert vals[5][1] == "● Онлайн"
            assert vals[5][5] == "USB"

            # dev7: legacy Tailscale online
            assert vals[6][0] == "Dev Legacy TS"
            assert vals[6][1] == "● Онлайн"
            assert vals[6][5] == "Tailscale"

            app.on_close()


def test_ui_grid_optional_preview_targets_and_feed_signature(tk_root):
    """Проверка опционального метода preview_targets: вызов только на активной вкладке и кэширование сигнатуры."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            # Переключаемся на вкладку Экраны USB
            app.notebook.select(str(app.preview_grid))

            dev1 = DeviceInfo(serial="USB_T1", state="device", state_display="Готов", is_network=False, connection_type="USB", is_ready=True, usb_info="1-1")
            dev2 = DeviceInfo(serial="USB_T2", state="device", state_display="Готов", is_network=False, connection_type="USB", is_ready=True, usb_info="1-2")

            targets = [dev1, dev2]
            app._link_usb_devices = targets
            app.preview_grid.preview_targets = MagicMock(return_value=targets)
            app._preview_paths = (fake_adb.path, fake_scrcpy.path, fake_scrcpy.version)
            app._preview_worker = MagicMock()
            app._preview_worker.update_devices.return_value = {"USB_STALE"}

            app._sync_preview_devices()
            app.preview_grid.preview_targets.assert_called_once()
            app._preview_worker.update_devices.assert_called_once_with(targets)

            # Повторный вызов без изменения сигнатуры не должен дергать update_devices
            app._preview_worker.update_devices.reset_mock()
            app._sync_preview_devices()
            app._preview_worker.update_devices.assert_not_called()

            # Переключение на другую вкладку не вызывает preview_targets
            app.preview_grid.preview_targets.reset_mock()
            app.notebook.select(str(app.tab_usb))
            app._sync_preview_devices()
            app.preview_grid.preview_targets.assert_not_called()

            app.on_close()


def test_ui_grid_optional_set_preview_source_and_source_for(tk_root):
    """Проверка опциональных методов set_preview_source и source_for."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)
            app.notebook.select(app.preview_grid)

            dev1 = DeviceInfo(serial="USB_1", state="device", state_display="Готов", is_network=False, connection_type="USB", is_ready=True, usb_info="1-1")
            app._link_usb_devices = [dev1]
            app.preview_grid.preview_targets = MagicMock(return_value=[dev1])
            app.preview_grid.set_preview_source = MagicMock()
            app._preview_worker = MagicMock()
            app._preview_worker.drain.return_value = {"USB_1": b"png_data"}
            app._preview_worker.source_for = MagicMock(return_value="video")

            app._poll_preview()

            app.preview_grid.set_preview_source.assert_called_with("USB_1", "video")

            # При закрытии устройства источник сбрасывается в None
            app._close_preview_devices(["USB_1"])
            app.preview_grid.set_preview_source.assert_called_with("USB_1", None)

            app.on_close()


def test_ui_grid_optional_set_device_names_lifecycle(tk_root):
    """Проверка set_device_names: вычисление, очистка при смене URL, сохранение при сбое и titles."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            app.preview_grid.set_device_names = MagicMock()

            # Создаем фейковую привязку в LinkRegistry
            mock_link = MagicMock()
            mock_link.serial = "USB_SERIAL_1"
            mock_link.hub_id = "hub_id_1"

            net_link = MagicMock()
            net_link.serial = "192.168.1.50:5555"
            net_link.hub_id = "hub_id_net"

            mock_registry = MagicMock()
            mock_registry.list.return_value = [mock_link, net_link]

            mock_service = MagicMock()
            mock_service.registry = mock_registry
            app._link_service = mock_service
            app._links_url = "https://server.example.com/api/devices"
            app._requested_devices_url = "https://server.example.com/api/devices"

            # Успешный ответ сервера с HubDevice
            hub_dev = HubDevice(id="hub_id_1", name="Pixel Lab Unit 1")
            app._link_hub_devices = [hub_dev, HubDevice(id="hub_id_net", name="Network record")]

            app._update_device_names()

            # Сетевое устройство отфильтровано, USB_SERIAL_1 сопоставлен
            assert app.preview_grid.inventory_device("USB_SERIAL_1").name == "Pixel Lab Unit 1"
            assert app.preview_grid.inventory_device("192.168.1.50:5555") is None
            assert app._get_device_title("USB_SERIAL_1") == "Pixel Lab Unit 1"

            # 2. Кратковременный сбой на том же сервере: имена сохраняются
            app._show_hub_error("Таймаут соединения")
            assert app._accepted_device_names == {"USB_SERIAL_1": "Pixel Lab Unit 1"}

            # 3. Смена URL сервера: имена очищаются
            app._requested_devices_url = "https://other.example.com/api/devices"
            app._reset_link_server()
            assert app._accepted_device_names == {}
            app.preview_grid.set_device_names.assert_called_with({})

            app.on_close()


def test_ui_feedback_retention_and_retry(tk_root):
    """Проверка, что обычное обновление не стирает обратную связь и кнопка повтора ошибок работает."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            # Устанавливаем фидбек
            app._set_feedback("Запущено окно для Pixel", duration=10.0)

            dev = DeviceInfo(serial="USB_DEV", state="device", state_display="Готов", is_network=False, connection_type="USB", is_ready=True)
            app._render_devices([dev])

            # Текст фидбека НЕ должен замениться на "Готово"
            assert app.status_msg_label.cget("text") == "Запущено окно для Pixel"

            # Обычный вызов trigger_refresh() также НЕ должен перетирать активный фидбек
            with patch.object(ctrl, "refresh_devices_async"):
                app.trigger_refresh()
            assert app.status_msg_label.cget("text") == "Запущено окно для Pixel"

            # Имитируем ошибку устройства в launch_queue
            app.launch_queue._items["USB_FAIL"] = MagicMock(state="failed", error="Device rejected connection")
            app._render_devices([dev])

            # Кнопка повтора сбоев активна
            assert str(app.btn_retry_failed.cget("state")) == "normal"
            assert "1" in app.btn_retry_failed.cget("text")

            # Повторяем сбой
            app.launch_queue.retry_failed = MagicMock(return_value=["USB_FAIL"])
            app.retry_failed_scrcpy()
            app.launch_queue.retry_failed.assert_called_once()

            app.on_close()


def test_ui_grid_paused_card_keeps_last_frame_and_clears_on_reconnect(tk_root):
    """Проверка контракта: карточки на паузе сохраняют последний кадр, реконнект/дисконнект очищает."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            app.notebook.select(str(app.preview_grid))
            app.preview_grid.set_preview = MagicMock()
            app.preview_grid.set_preview_source = MagicMock()
            app._preview_paths = (fake_adb.path, fake_scrcpy.path, fake_scrcpy.version)
            app._preview_worker = MagicMock()

            # Устройство подключено и получает кадр
            dev1 = DeviceInfo(
                serial="USB_DEV1",
                transport_id=10,
                usb_info="1-1",
                state="device",
                state_display="Готов",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )
            app._link_usb_devices = [dev1]
            app.preview_grid.preview_targets = MagicMock(return_value=[dev1])
            app._sync_preview_devices()

            app._preview_worker.drain.return_value = {"USB_DEV1": b"frame_1"}
            app._poll_preview()

            app.preview_grid.set_preview.assert_called_with("USB_DEV1", b"frame_1")
            assert app._preview_connection_keys.get("USB_DEV1") == ("USB_DEV1", "1-1", "10", None)

            app.preview_grid.set_preview.reset_mock()
            app.preview_grid.set_preview_source.reset_mock()

            # 1. Выбывание из preview_targets() при неизменном ключе соединения (same connection paused card)
            app.preview_grid.preview_targets = MagicMock(return_value=[])
            app._preview_worker.update_devices.return_value = {"USB_DEV1"}
            app._sync_preview_devices()

            # set_preview(serial, None) НЕ должен быть вызван — карточка сохраняет последний кадр!
            app.preview_grid.set_preview.assert_not_called()
            # set_preview_source(serial, None) вызывается для сброса источника
            app.preview_grid.set_preview_source.assert_called_with("USB_DEV1", None)

            # Вызов _poll_preview с запоздавшим кадром для устройства на паузе не должен перерисовывать его
            app._preview_worker.drain.return_value = {"USB_DEV1": b"late_frame_while_paused"}
            app.preview_grid.set_preview.reset_mock()
            app._poll_preview()
            app.preview_grid.set_preview.assert_not_called()

            # Переключение на другую вкладку также не стирает кадр подключенного устройства
            app.preview_grid.set_preview.reset_mock()
            app.preview_grid.set_preview_source.reset_mock()
            app.notebook.select(str(app.tab_usb))
            app._sync_preview_devices()
            app.preview_grid.set_preview.assert_not_called()
            app.preview_grid.set_preview_source.assert_called_with("USB_DEV1", None)

            # Опрос на неактивной вкладке не рисует запоздавшие кадры
            app._preview_worker.drain.return_value = {"USB_DEV1": b"late_frame_inactive"}
            app.preview_grid.set_preview.reset_mock()
            app._poll_preview()
            app.preview_grid.set_preview.assert_not_called()

            # Возврат на вкладку превью
            app.notebook.select(str(app.preview_grid))

            # 2. Физическое отключение устройства: очистка кадра
            app.preview_grid.set_preview.reset_mock()
            app.preview_grid.set_preview_source.reset_mock()
            app._link_usb_devices = []
            app.preview_grid.preview_targets = MagicMock(return_value=[])
            app._sync_preview_devices()

            app.preview_grid.set_preview.assert_called_with("USB_DEV1", None)
            assert "USB_DEV1" not in app._preview_connection_keys

            # 3. Реконнект устройства с изменением transport_id/usb_info
            app.preview_grid.set_preview.reset_mock()
            app.preview_grid.set_preview_source.reset_mock()

            dev1_v2 = DeviceInfo(
                serial="USB_DEV1",
                transport_id=20,
                usb_info="1-2",
                state="device",
                state_display="Готов",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )
            app._link_usb_devices = [dev1_v2]
            app.preview_grid.preview_targets = MagicMock(return_value=[dev1_v2])
            app._sync_preview_devices()
            app._preview_worker.drain.return_value = {"USB_DEV1": b"frame_v2"}
            app._poll_preview()
            app.preview_grid.set_preview.assert_called_with("USB_DEV1", b"frame_v2")

            app.preview_grid.set_preview.reset_mock()
            app.preview_grid.set_preview_source.reset_mock()

            # Изменение transport_id (переподключение) очищает устаревший кадр
            dev1_v3 = DeviceInfo(
                serial="USB_DEV1",
                transport_id=30,
                usb_info="1-2",
                state="device",
                state_display="Готов",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )
            app._link_usb_devices = [dev1_v3]
            app.preview_grid.preview_targets = MagicMock(return_value=[dev1_v3])
            app._sync_preview_devices()

            app.preview_grid.set_preview.assert_called_with("USB_DEV1", None)

            app.on_close()


def test_ui_link_edit_immediate_propagation(tk_root, tmp_path):
    """Проверка обновления имён после успешной привязки и удаления."""
    from desktop.device_links import LinkRegistry
    from desktop.link_service import DeviceLinkService

    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")
    registry = LinkRegistry(tmp_path / "links.json")
    service = DeviceLinkService(registry=registry)

    with (
        patch("desktop.controller.find_adb", return_value=fake_adb),
        patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy),
        patch.object(DesktopApp, "_update_device_names") as update_names,
    ):
        app = DesktopApp(tk_root)
        update_names.reset_mock()

        panel = app.link_panel
        panel.set_context(
            service=service,
            local_devices=[DeviceInfo(
                serial="PHONE", state="device", state_display="Готов", is_network=False,
                connection_type="USB", is_ready=True, usb_info="usb:1",
            )],
            hub_devices=[HubDevice(id="HUB_PHONE", name="Телефон", online=True)],
        )
        panel.select_usb("PHONE")
        panel.select_hub("HUB_PHONE")
        panel._link_button.invoke()
        assert [(link.serial, link.hub_id) for link in registry.list()] == [("PHONE", "HUB_PHONE")]
        update_names.assert_called_once_with()

        panel._confirm_callback = lambda *_: True
        panel.select_pair("PHONE", "HUB_PHONE")
        panel._unlink_button.invoke()
        assert registry.list() == []
        assert update_names.call_count == 2

        app.on_close()


def test_ui_launch_scrcpy_mixed_selection_feedback(tk_root):
    """Проверка отображения фидбека при смешанном выборе (сетевые + уже запущенные/в очереди USB)."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            usb_dev = DeviceInfo(serial="USB_DEV", state="device", state_display="Готов", is_network=False, connection_type="USB", is_ready=True)
            net_dev = DeviceInfo(serial="192.168.1.10:5555", state="device", state_display="Готов", is_network=True, connection_type="TCP/IP", is_ready=True)

            ctrl.get_device = MagicMock(side_effect=lambda s: usb_dev if s == "USB_DEV" else net_dev)
            ctrl.scrcpy_manager.is_running = MagicMock(return_value=True)

            # Пользователь выбирает оба устройства: USB_DEV (уже запущен) и сетевое устройство
            with patch.object(app, "trigger_refresh"):
                app._launch_scrcpy(["USB_DEV", "192.168.1.10:5555"])

            # Должно быть информационное сообщение, содержащее и статус очереди/запуска, и информацию о пропущенных сетевых
            feedback_text = app.status_msg_label.cget("text")
            assert "уже запущены или находятся в очереди" in feedback_text
            assert "сетевых" in feedback_text

            app.on_close()


def test_ui_poll_preview_refreshes_source_on_video_loss_without_frame(tk_root):
    """Проверка: _poll_preview обновляет источник при потере видео даже без новых кадров (ровно 1 раз)."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)
            app.notebook.select(app.preview_grid)

            app.preview_grid.set_preview_source = MagicMock()
            app._preview_worker = MagicMock()
            dev1 = DeviceInfo(
                serial="USB_LOSS",
                transport_id=1,
                usb_info="1-1",
                state="device",
                state_display="Готов",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )
            app._link_usb_devices = [dev1]
            app.preview_grid.preview_targets = MagicMock(return_value=[dev1])

            # 1. Начальный опрос: видео активно, возвращен кадр
            app._preview_worker.source_for = MagicMock(return_value="video")
            app._preview_worker.drain.return_value = {"USB_LOSS": b"frame_video"}
            app._poll_preview()

            app.preview_grid.set_preview_source.assert_called_with("USB_LOSS", "video")
            assert app._preview_sources.get("USB_LOSS") == "video"

            app.preview_grid.set_preview_source.reset_mock()

            # 2. Потеря видео (переход на snapshot или None), но новых кадров drain() НЕ вернул!
            app._preview_worker.source_for.return_value = "snapshot"
            app._preview_worker.drain.return_value = {}  # Кадров нет!

            app._poll_preview()

            # Источник должен обновиться до snapshot, чтобы потеря видео была видна
            app.preview_grid.set_preview_source.assert_called_once_with("USB_LOSS", "snapshot")
            assert app._preview_sources.get("USB_LOSS") == "snapshot"

            # 3. Следующий опрос: кадров по-прежнему нет, источник не изменился — повторного вызова нет
            app.preview_grid.set_preview_source.reset_mock()
            app._poll_preview()
            app.preview_grid.set_preview_source.assert_not_called()

            app.on_close()


def test_ui_poll_preview_fallback_flags_without_source_for(tk_root):
    """Проверка: _poll_preview использует публичные PreviewFeed.source_for и PreviewGrid.preview_targets,
    фильтрует кадры по активной вкладке и enrolled preview_targets (включая выбранные вне viewport,
    исключая карточки на паузе и отключенные), и безопасно обрабатывает поздние кадры."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)
            app.notebook.select(app.preview_grid)

            app.preview_grid.set_preview = MagicMock()
            app.preview_grid.set_preview_source = MagicMock()

            dev_admitted = DeviceInfo(
                serial="USB_FEED",
                transport_id=1,
                usb_info="1-1",
                state="device",
                state_display="Готов",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )
            dev_paused = DeviceInfo(
                serial="USB_PAUSED",
                transport_id=2,
                usb_info="1-2",
                state="device",
                state_display="Готов",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )
            dev_selected_offscreen = DeviceInfo(
                serial="USB_OFFSCREEN_SEL",
                transport_id=3,
                usb_info="1-3",
                state="device",
                state_display="Готов",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )
            app._link_usb_devices = [dev_admitted, dev_paused, dev_selected_offscreen]

            # Enrolled targets: dev_admitted и dev_selected_offscreen (выбран вне viewport), dev_paused на паузе
            enrolled = [dev_admitted, dev_selected_offscreen]
            app.preview_grid.preview_targets = MagicMock(return_value=enrolled)

            sources = {"USB_FEED": "video", "USB_OFFSCREEN_SEL": "snapshot", "USB_PAUSED": None}
            worker = MagicMock()
            worker.source_for = MagicMock(side_effect=lambda s: sources.get(s))
            app._preview_worker = worker

            # 1. Смешанные допущенные и карточки на паузе + поздний кадр вне enrolled targets
            worker.drain.return_value = {
                "USB_FEED": b"frame_v",
                "USB_OFFSCREEN_SEL": b"frame_offscreen",
                "USB_PAUSED": b"late_frame_paused",
                "USB_DISCONNECTED": b"late_frame_disc",
            }
            app._poll_preview()

            # Допущенные карточки (включая выбранную вне viewport) отрисованы
            app.preview_grid.set_preview.assert_any_call("USB_FEED", b"frame_v")
            app.preview_grid.set_preview.assert_any_call("USB_OFFSCREEN_SEL", b"frame_offscreen")
            assert app._preview_sources.get("USB_FEED") == "video"
            assert app._preview_sources.get("USB_OFFSCREEN_SEL") == "snapshot"

            # Карточка на паузе и отключенная карточка НЕ должны отрисовываться или менять источник
            calls_set_preview = [call.args[0] for call in app.preview_grid.set_preview.call_args_list]
            assert "USB_PAUSED" not in calls_set_preview
            assert "USB_DISCONNECTED" not in calls_set_preview

            calls_set_source = [call.args[0] for call in app.preview_grid.set_preview_source.call_args_list]
            assert "USB_PAUSED" not in calls_set_source
            assert "USB_DISCONNECTED" not in calls_set_source

            # 2. Неактивная вкладка: воркер опустошается, но отрисовка и обновление источника не происходят
            app.preview_grid.set_preview.reset_mock()
            app.preview_grid.set_preview_source.reset_mock()
            worker.drain.reset_mock()
            worker.drain.return_value = {"USB_FEED": b"frame_while_inactive"}

            app.notebook.select(str(app.tab_usb))
            app._poll_preview()

            worker.drain.assert_called_once()
            app.preview_grid.set_preview.assert_not_called()
            app.preview_grid.set_preview_source.assert_not_called()

            # 3. Возврат на вкладку превью: обновление источника для допущенных устройств даже без новых кадров (потеря видео)
            app.notebook.select(str(app.preview_grid))
            app.preview_grid.set_preview.reset_mock()
            app.preview_grid.set_preview_source.reset_mock()

            sources["USB_FEED"] = "pending"  # видео потеряно, ожидается кадр снимка
            worker.drain.return_value = {}  # новых кадров нет

            app._poll_preview()

            app.preview_grid.set_preview.assert_not_called()
            app.preview_grid.set_preview_source.assert_called_once_with("USB_FEED", "pending")
            assert app._preview_sources.get("USB_FEED") == "pending"

            # 4. Появление нового кадра снимка переводит источник в snapshot
            app.preview_grid.set_preview_source.reset_mock()
            sources["USB_FEED"] = "snapshot"
            worker.drain.return_value = {"USB_FEED": b"frame_snapshot"}

            app._poll_preview()

            app.preview_grid.set_preview.assert_called_with("USB_FEED", b"frame_snapshot")
            app.preview_grid.set_preview_source.assert_called_once_with("USB_FEED", "snapshot")
            assert app._preview_sources.get("USB_FEED") == "snapshot"

            app.on_close()


def test_ui_poll_preview_no_usb_devices_does_not_set_snapshot_on_disconnected(tk_root):
    """Проверка: если нет USB-устройств, _poll_preview не устанавливает 'snapshot' отключенным устройствам."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            app.preview_grid.set_preview_source = MagicMock()
            app._preview_worker = MagicMock()
            app._preview_worker.drain.return_value = {}
            app._link_usb_devices = []
            app._preview_sources = {"DISCONNECTED_DEV": "video"}

            app._poll_preview()

            # preview_grid.set_preview_source НЕ должен вызываться для установки snapshot!
            app.preview_grid.set_preview_source.assert_not_called()

            app.on_close()


def test_ui_stop_all_scrcpy_clears_preview_sources(tk_root):
    """Проверка: stop_all_scrcpy использует _clear_preview_source и очищает _preview_sources."""
    fake_adb = BinaryInfo(name="adb", found=True, path="/fake/adb")
    fake_scrcpy = BinaryInfo(name="scrcpy", found=True, path="/fake/scrcpy")

    with patch("desktop.controller.find_adb", return_value=fake_adb):
        with patch("desktop.controller.find_scrcpy", return_value=fake_scrcpy):
            ctrl = AppController()
            app = DesktopApp(tk_root, controller=ctrl)

            app.preview_grid.set_preview_source = MagicMock()
            dev1 = DeviceInfo(
                serial="USB_STOP",
                transport_id=1,
                usb_info="1-1",
                state="device",
                state_display="Готов",
                is_network=False,
                connection_type="USB",
                is_ready=True,
            )
            app._link_usb_devices = [dev1]
            app._preview_sources = {"USB_STOP": "video"}

            app.stop_all_scrcpy()

            app.preview_grid.set_preview_source.assert_called_with("USB_STOP", None)
            assert "USB_STOP" not in app._preview_sources

            app.on_close()
