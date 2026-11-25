"""Тесты для компактного мастера «Подключить телефон» (UsbSetupView).

Проверяет:
- отображение одного конкретного действия в каждом из 11 состояний;
- рекомендации для пустого списка (кабель с передачей данных, разблокировка, отладка);
- подсказки авторизации RSA для unauthorized;
- отображение количества готовых телефонов для ready;
- раздельный показ готовых и мешающих факторов для ready_with_issues;
- доступность «Готово» строго при наличии подтверждённого USB-телефона;
- вызовы колбэков on_refresh, on_paths, on_done;
- управление с клавиатуры (Enter, Esc);
- динамическое обновление состояния при переподключении;
- размещение в компактном окне без переполнения и быстродействие.
"""

from __future__ import annotations

import gc
import time
import tkinter as tk
from unittest.mock import MagicMock
import unittest

from desktop.usb_setup_view import UsbSetupView, VALID_STATUSES, _plural_phones


class TestHelpers(unittest.TestCase):
    """Тесты вспомогательных функций склонения."""

    def test_plural_phones(self) -> None:
        self.assertEqual(_plural_phones(1), "1 телефон")
        self.assertEqual(_plural_phones(2), "2 телефона")
        self.assertEqual(_plural_phones(4), "4 телефона")
        self.assertEqual(_plural_phones(5), "5 телефонов")
        self.assertEqual(_plural_phones(11), "11 телефонов")
        self.assertEqual(_plural_phones(21), "21 телефон")


class TestUsbSetupView(unittest.TestCase):
    """Комплексные тесты компонента UsbSetupView."""

    @classmethod
    def setUpClass(cls) -> None:
        try:
            cls.root = tk.Tk()
        except tk.TclError as exc:
            raise unittest.SkipTest("Графический дисплей недоступен") from exc
        cls.addClassCleanup(cls.root.destroy)
        cls.root.withdraw()

    def setUp(self) -> None:
        self.on_refresh_mock = MagicMock()
        self.on_paths_mock = MagicMock()
        self.on_done_mock = MagicMock()

        self.view = UsbSetupView(
            self.root,
            on_refresh=self.on_refresh_mock,
            on_paths=self.on_paths_mock,
            on_done=self.on_done_mock,
        )
        self.view.pack()

    def tearDown(self) -> None:
        self.view.destroy()
        del self.view
        gc.collect()

    # -------------------------------------------------------------------------
    # 1. Начальное состояние
    # -------------------------------------------------------------------------

    def test_initial_state(self) -> None:
        self.assertEqual(self.view.get_current_status(), "checking")
        self.assertFalse(self.view.is_done_enabled())
        self.assertEqual(str(self.view._btn_done.cget("state")), "disabled")

    # -------------------------------------------------------------------------
    # 2. Состояние empty: рекомендации по кабелю, разблокировке и отладке
    # -------------------------------------------------------------------------

    def test_empty_state_action_and_recommendations(self) -> None:
        self.view.set_status({"status": "empty"})

        self.assertEqual(self.view.get_current_status(), "empty")
        self.assertFalse(self.view.is_done_enabled())

        action_text = self.view.get_next_action_text()
        # Проверяем обязательные указания
        self.assertIn("передачей данных", action_text)
        self.assertIn("Разблокируйте экран", action_text)
        self.assertIn("Отладку по USB", action_text)

        # Причина неизвестна
        details_text = self.view._lbl_details.cget("text")
        self.assertIn("неизвестна", details_text.lower())

        # Клик по кнопке «Проверить снова» вызывает on_refresh
        self.view._btn_refresh.invoke()
        self.on_refresh_mock.assert_called_once()

    # -------------------------------------------------------------------------
    # 3. Состояние unauthorized: подсказка подтверждения доверия
    # -------------------------------------------------------------------------

    def test_unauthorized_state_action(self) -> None:
        self.view.set_status({"status": "unauthorized", "unauthorized_count": 2})

        self.assertEqual(self.view.get_current_status(), "unauthorized")
        self.assertFalse(self.view.is_done_enabled())

        action_text = self.view.get_next_action_text()
        self.assertIn("Разрешить отладку по USB", action_text)
        self.assertIn("Разрешить", action_text)

    # -------------------------------------------------------------------------
    # 4. Состояние adb_missing: кнопка и действие настройки путей
    # -------------------------------------------------------------------------

    def test_adb_missing_action_and_paths_callback(self) -> None:
        self.view.set_status({"status": "adb_missing"})

        self.assertEqual(self.view.get_current_status(), "adb_missing")
        self.assertFalse(self.view.is_done_enabled())

        action_text = self.view.get_next_action_text()
        self.assertIn("Настройки ADB", action_text)

        # Клик по кнопке путей вызывает on_paths
        self.view._btn_paths.invoke()
        self.on_paths_mock.assert_called_once()

    # -------------------------------------------------------------------------
    # 5. Состояние adb_error: показ ошибки и повтор
    # -------------------------------------------------------------------------

    def test_adb_error_action(self) -> None:
        self.view.set_status({
            "status": "adb_error",
            "error_message": "Порт ADB 5037 занят сторонним процессом",
        })

        self.assertEqual(self.view.get_current_status(), "adb_error")
        self.assertIn("5037", self.view._lbl_details.cget("text"))
        self.assertFalse(self.view.is_done_enabled())

        self.view.trigger_refresh()
        self.on_refresh_mock.assert_called_once()

    # -------------------------------------------------------------------------
    # 6. Состояние ready: количество телефонов и доступность «Готово»
    # -------------------------------------------------------------------------

    def test_ready_state_and_done(self) -> None:
        self.view.set_status({"status": "ready", "ready_count": 3})

        self.assertEqual(self.view.get_current_status(), "ready")
        self.assertTrue(self.view.is_done_enabled())
        self.assertEqual(str(self.view._btn_done.cget("state")), "normal")

        headline = self.view.get_status_title()
        self.assertIn("3 телефона", headline)

        # Вызов «Готово»
        self.view._btn_done.invoke()
        self.on_done_mock.assert_called_once()

    # -------------------------------------------------------------------------
    # 7. Состояние ready_with_issues: раздельный показ готовых и мешающих
    # -------------------------------------------------------------------------

    def test_ready_with_issues_breakdown(self) -> None:
        self.view.set_status({
            "status": "ready_with_issues",
            "ready_count": 2,
            "unauthorized_count": 1,
            "offline_count": 1,
            "ambiguous_count": 0,
        })

        self.assertEqual(self.view.get_current_status(), "ready_with_issues")
        # «Готово» доступно, так как есть готовые устройства (2)
        self.assertTrue(self.view.is_done_enabled())

        headline = self.view.get_status_title()
        self.assertIn("2 телефона", headline)

        # Проверяем отображение того, что мешает остальным
        summary_text = self.view._lbl_summary.cget("text")
        self.assertIn("подтверждения доверия", summary_text)
        self.assertIn("1 телефон", summary_text)
        self.assertIn("офлайн", summary_text)

        # Действие предлагает либо продолжить с 2 готовыми, либо устранить неполадки
        action_text = self.view.get_next_action_text()
        self.assertIn("2 готовыми", action_text)

        # Завершение разрешено
        done_result = self.view.trigger_done()
        self.assertTrue(done_result)
        self.on_done_mock.assert_called_once()

    # -------------------------------------------------------------------------
    # 8. Покрытие всех 11 статусов
    # -------------------------------------------------------------------------

    def test_all_11_statuses_have_concrete_action(self) -> None:
        for st in VALID_STATUSES:
            snap = {
                "status": st,
                "ready_count": 1 if "ready" in st else 0,
                "unauthorized_count": 1 if st == "unauthorized" else 0,
                "offline_count": 1 if st == "offline" else 0,
                "ambiguous_count": 1 if st == "ambiguous" else 0,
                "unverified_count": 1 if st == "unverified" else 0,
            }
            self.view.set_status(snap)
            self.assertEqual(self.view.get_current_status(), st)
            self.assertTrue(len(self.view.get_status_title()) > 0)
            self.assertTrue(len(self.view.get_next_action_text()) > 0)

            # Проверяем инвариант кнопки «Готово»
            if "ready" in st:
                self.assertTrue(self.view.is_done_enabled())
            else:
                self.assertFalse(self.view.is_done_enabled())

    # -------------------------------------------------------------------------
    # 9. Управление с клавиатуры (Enter, Esc)
    # -------------------------------------------------------------------------

    def test_keyboard_return_key(self) -> None:
        # 1. При отсутствии готовых телефонов Enter триггерит on_refresh, а не on_done
        self.view.set_status({"status": "empty", "ready_count": 0})
        self.view._on_key_return(None)
        self.on_done_mock.assert_not_called()
        self.on_refresh_mock.assert_called_once()

        # 2. При наличии готовых телефонов Enter вызывает on_done
        self.view.set_status({"status": "ready", "ready_count": 1})
        self.view._on_key_return(None)
        self.on_done_mock.assert_called_once()

    def test_keyboard_escape_key(self) -> None:
        # При готовом телефоне Esc вызывает завершение
        self.view.set_status({"status": "ready", "ready_count": 1})
        self.view._on_key_escape(None)
        self.on_done_mock.assert_called_once()

    # -------------------------------------------------------------------------
    # 10. Обновление состояния после переподключения
    # -------------------------------------------------------------------------

    def test_reconnect_lifecycle_transitions(self) -> None:
        # Шаг 1: Телефона нет
        self.view.set_status({"status": "empty", "ready_count": 0})
        self.assertFalse(self.view.is_done_enabled())
        self.assertIn("передачей данных", self.view.get_next_action_text())

        # Шаг 2: Вставили провод, ждёт авторизации
        self.view.set_status({"status": "unauthorized", "unauthorized_count": 1, "ready_count": 0})
        self.assertFalse(self.view.is_done_enabled())
        self.assertIn("Разрешить", self.view.get_next_action_text())

        # Шаг 3: Нажали разрешить на экране -> Готов
        self.view.set_status({"status": "ready", "ready_count": 1})
        self.assertTrue(self.view.is_done_enabled())
        self.assertIn("Готово", self.view.get_next_action_text())

        # Шаг 4: Выдернули провод -> offline
        self.view.set_status({"status": "offline", "offline_count": 1, "ready_count": 0})
        self.assertFalse(self.view.is_done_enabled())
        self.assertIn("Переподключите", self.view.get_next_action_text())

    # -------------------------------------------------------------------------
    # 11. Компактное окно и быстродействие без зависаний
    # -------------------------------------------------------------------------

    def test_compact_layout_and_fast_execution(self) -> None:
        start_time = time.monotonic()

        # Симулируем событие изменения геометрии в компактное окно (480x360)
        class MockConfigEvent:
            width = 480
            height = 360

        self.view._on_configure(MockConfigEvent())  # type: ignore

        # Серия быстрых обновлений состояния
        for st in ("checking", "empty", "unauthorized", "ready_with_issues", "ready"):
            self.view.set_status({"status": st, "ready_count": 1 if "ready" in st else 0})

        elapsed = time.monotonic() - start_time
        self.assertLess(elapsed, 1.5, f"Мастер выполнялся слишком долго: {elapsed:.2f}с")


if __name__ == "__main__":
    unittest.main()
