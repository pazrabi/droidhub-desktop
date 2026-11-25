"""Тесты для компактной карточки телефона (PhoneCardView).

Проверяет:
- пустое состояние при set_phone(None);
- раздельное отображение маршрутов USB и Hub;
- отображение заряда (прочерк при None, пометка старых данных при battery_stale);
- показ причины недоступности проверки или экрана;
- блокировку/активность кнопок по флагам can_check и can_open_screen;
- вызовы всех четырёх колбэков с точным device_id;
- переходы состояний готов → отключён → готов;
- клавиатурные команды и работу в компактной ширине.
"""

from __future__ import annotations

import gc
import time
import tkinter as tk
from unittest.mock import MagicMock
import unittest

from desktop.phone_card_view import PhoneCardView


class TestPhoneCardView(unittest.TestCase):
    """Комплексные тесты компонента PhoneCardView."""

    @classmethod
    def setUpClass(cls) -> None:
        try:
            cls.root = tk.Tk()
        except tk.TclError as exc:
            raise unittest.SkipTest("Графический дисплей недоступен") from exc
        cls.root.withdraw()
        cls.addClassCleanup(cls.root.destroy)

    def setUp(self) -> None:
        self.on_check_mock = MagicMock()
        self.on_open_screen_mock = MagicMock()
        self.on_diagnostics_mock = MagicMock()
        self.on_rename_mock = MagicMock()

        self.view = PhoneCardView(
            self.root,
            on_check=self.on_check_mock,
            on_open_screen=self.on_open_screen_mock,
            on_diagnostics=self.on_diagnostics_mock,
            on_rename=self.on_rename_mock,
        )
        self.view.pack()

    def tearDown(self) -> None:
        self.view.destroy()
        del self.view
        gc.collect()

    # -------------------------------------------------------------------------
    # 1. Пустое состояние
    # -------------------------------------------------------------------------

    def test_empty_state_on_none(self) -> None:
        self.view.set_phone(None)

        self.assertTrue(self.view.is_empty_state_visible())
        self.assertIsNone(self.view.get_phone())
        self.assertIsNone(self.view.get_device_id())

    # -------------------------------------------------------------------------
    # 2. Раздельное отображение USB и Hub, поля и свежий заряд
    # -------------------------------------------------------------------------

    def test_display_phone_details(self) -> None:
        snapshot = {
            "device_id": "dev_01",
            "name": "Redmi Note 11",
            "model": "2201117TY",
            "groups": ["Стенд", "Лаборатория"],
            "last_seen": "14:20:00",
            "usb_state": "Готов · USB",
            "hub_state": "Привязан · Онлайн",
            "battery": 82,
            "battery_stale": False,
            "busy": False,
            "can_check": True,
            "can_open_screen": True,
            "reason": None,
        }
        self.view.set_phone(snapshot)

        self.assertFalse(self.view.is_empty_state_visible())
        self.assertEqual(self.view.get_device_id(), "dev_01")

        # Раздельное отображение маршрутов
        self.assertEqual(self.view.get_usb_text(), "Готов · USB")
        self.assertEqual(self.view.get_hub_text(), "Привязан · Онлайн")

        # Заряд свежий
        self.assertEqual(self.view.get_battery_text(), "82%")

        # Кнопки активны
        self.assertTrue(self.view.is_check_enabled())
        self.assertTrue(self.view.is_open_screen_enabled())

    # -------------------------------------------------------------------------
    # 3. Неизвестный заряд и пометка устаревшего
    # -------------------------------------------------------------------------

    def test_unknown_battery_shows_dash(self) -> None:
        self.view.set_phone({"device_id": "dev_02", "battery": None})
        self.assertEqual(self.view.get_battery_text(), "—")

    def test_stale_battery_marked(self) -> None:
        self.view.set_phone({"device_id": "dev_02", "battery": 63, "battery_stale": True})
        bat_text = self.view.get_battery_text()
        self.assertIn("63%", bat_text)
        self.assertIn("старые данные", bat_text)

    # -------------------------------------------------------------------------
    # 4. Причина недоступности и отключение кнопок
    # -------------------------------------------------------------------------

    def test_reason_shown_and_buttons_disabled(self) -> None:
        self.view.set_phone({
            "device_id": "dev_03",
            "can_check": False,
            "can_open_screen": False,
            "reason": "Телефон заблокирован другим оператором",
        })

        self.assertFalse(self.view.is_check_enabled())
        self.assertFalse(self.view.is_open_screen_enabled())

        reason_text = self.view.get_reason_text()
        self.assertIn("заблокирован другим оператором", reason_text)

        # Вызов не приводит к вызову колбэков при disabled
        self.assertFalse(self.view.trigger_check())
        self.on_check_mock.assert_not_called()

        self.assertFalse(self.view.trigger_open_screen())
        self.on_open_screen_mock.assert_not_called()

    # -------------------------------------------------------------------------
    # 5. Точные вызовы всех четырёх колбэков с device_id
    # -------------------------------------------------------------------------

    def test_callbacks_receive_device_id(self) -> None:
        self.view.set_phone({
            "device_id": "dev_exact_id",
            "can_check": True,
            "can_open_screen": True,
        })

        # 1. Проверить
        self.view._btn_check.invoke()
        self.on_check_mock.assert_called_once_with("dev_exact_id")

        # 2. Экран
        self.view._btn_screen.invoke()
        self.on_open_screen_mock.assert_called_once_with("dev_exact_id")

        # 3. Диагностика
        self.view._btn_diag.invoke()
        self.on_diagnostics_mock.assert_called_once_with("dev_exact_id")

        # 4. Переименование
        self.view._btn_rename.invoke()
        self.on_rename_mock.assert_called_once_with("dev_exact_id")

    # -------------------------------------------------------------------------
    # 6. Переходы готов → отключён → готов
    # -------------------------------------------------------------------------

    def test_lifecycle_transitions_ready_disconnected_ready(self) -> None:
        # Фаза 1: Готов
        self.view.set_phone({
            "device_id": "dev_cycle",
            "usb_state": "Готов · USB",
            "battery": 90,
            "battery_stale": False,
            "can_check": True,
            "can_open_screen": True,
            "reason": None,
        })
        self.assertTrue(self.view.is_check_enabled())
        self.assertTrue(self.view.is_open_screen_enabled())
        self.assertEqual(self.view.get_battery_text(), "90%")
        self.assertEqual(self.view.get_reason_text(), "")

        # Фаза 2: Отключён (кабель выдернули)
        self.view.set_phone({
            "device_id": "dev_cycle",
            "usb_state": "Отключён",
            "battery": 90,
            "battery_stale": True,
            "can_check": False,
            "can_open_screen": False,
            "reason": "Кабель USB отключён",
        })
        self.assertFalse(self.view.is_check_enabled())
        self.assertFalse(self.view.is_open_screen_enabled())
        self.assertIn("старые данные", self.view.get_battery_text())
        self.assertIn("отключён", self.view.get_reason_text())

        # Фаза 3: Снова готов (кабель вернули)
        self.view.set_phone({
            "device_id": "dev_cycle",
            "usb_state": "Готов · USB",
            "battery": 91,
            "battery_stale": False,
            "can_check": True,
            "can_open_screen": True,
            "reason": None,
        })
        self.assertTrue(self.view.is_check_enabled())
        self.assertTrue(self.view.is_open_screen_enabled())
        self.assertEqual(self.view.get_battery_text(), "91%")
        self.assertEqual(self.view.get_reason_text(), "")

    # -------------------------------------------------------------------------
    # 7. Клавиатурные команды
    # -------------------------------------------------------------------------

    def test_keyboard_actions(self) -> None:
        self.view.set_phone({
            "device_id": "dev_keys",
            "can_check": True,
            "can_open_screen": True,
        })

        # Клавиши 'c', 's', 'd', 'r'
        self.view._handle_check()
        self.on_check_mock.assert_called_with("dev_keys")

        self.view._handle_open_screen()
        self.on_open_screen_mock.assert_called_with("dev_keys")

        self.view._handle_diagnostics()
        self.on_diagnostics_mock.assert_called_with("dev_keys")

        self.view._handle_rename()
        self.on_rename_mock.assert_called_with("dev_keys")

    # -------------------------------------------------------------------------
    # 8. Компактная ширина и быстродействие
    # -------------------------------------------------------------------------

    def test_compact_width_and_fast_execution(self) -> None:
        start_time = time.monotonic()

        class MockConfigEvent:
            width = 280
            height = 380

        self.view._on_configure(MockConfigEvent())  # type: ignore

        # Серия обновлений
        for i in range(10):
            self.view.set_phone({
                "device_id": f"dev_{i}",
                "name": f"Phone {i}",
                "usb_state": "Готов · USB",
                "hub_state": "Не привязан",
                "battery": i * 10,
                "battery_stale": i % 2 == 0,
                "can_check": True,
                "can_open_screen": True,
            })
    
        self.view.set_phone(None)

        elapsed = time.monotonic() - start_time
        self.assertLess(elapsed, 1.0, f"Карточка выполнялась слишком долго: {elapsed:.2f}с")


if __name__ == "__main__":
    unittest.main()
