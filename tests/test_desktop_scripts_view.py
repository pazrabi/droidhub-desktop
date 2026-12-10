"""Тесты для компонента «Скрипты» (ScriptsView).

Проверяет:
- подтверждение области запуска (scope confirmation);
- настройку и передачу порога заряда (battery threshold 0–100);
- доступность отмены во время работы (on_cancel);
- адресный повтор только для упавшего телефона при safe_retry (on_retry);
- вывод частичного итога строго после завершения всех целей;
- совместимость со снимками RunStore;
- отсутствие зависаний и быстрый неблокирующий отклик.
"""

from __future__ import annotations

import gc
import time
import tkinter as tk
from unittest.mock import MagicMock
import unittest

from desktop import theme
from desktop.scripts_view import ScriptsView, TargetRow


class TestTargetRow(unittest.TestCase):
    """Тесты нормализации данных устройств для проверки готовности."""

    def test_from_dict(self) -> None:
        raw = {
            "device_id": "dev_01",
            "name": "Phone A-01",
            "model": "RMX3690",
            "battery": 85,
            "status": "Готов · USB",
        }
        row = TargetRow.from_raw(raw)
        self.assertEqual(row.device_id, "dev_01")
        self.assertEqual(row.name, "Phone A-01")
        self.assertEqual(row.model, "RMX3690")
        self.assertEqual(row.battery, 85)
        self.assertEqual(row.status, "Готов · USB")

    def test_from_string(self) -> None:
        row = TargetRow.from_raw("serial_xyz")
        self.assertEqual(row.device_id, "serial_xyz")
        self.assertEqual(row.name, "serial_xyz")

    def test_from_invalid_type_raises(self) -> None:
        with self.assertRaises(TypeError):
            TargetRow.from_raw(12345)


class TestScriptsView(unittest.TestCase):
    """Комплексные тесты виджета ScriptsView."""

    @classmethod
    def setUpClass(cls) -> None:
        try:
            cls.root = tk.Tk()
        except tk.TclError as exc:
            raise unittest.SkipTest("Графический дисплей недоступен") from exc
        cls.addClassCleanup(cls.root.destroy)
        cls.root.withdraw()
        theme.install(cls.root)

    def setUp(self) -> None:
        self.on_start_mock = MagicMock()
        self.on_cancel_mock = MagicMock()
        self.on_retry_mock = MagicMock()

        self.view = ScriptsView(
            self.root,
            on_start=self.on_start_mock,
            on_cancel=self.on_cancel_mock,
            on_retry=self.on_retry_mock,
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
        self.assertEqual(self.view.get_targets(), [])
        self.assertEqual(self.view.get_battery_threshold(), 20)
        self.assertFalse(self.view.is_scope_confirmed())
        # Кнопки запуска и отмены должны быть заблокированы
        self.assertEqual(str(self.view._btn_start.cget("state")), "disabled")
        self.assertEqual(str(self.view._btn_cancel.cget("state")), "disabled")
        self.assertFalse(self.view.is_partial_summary_visible())

    def test_compact_report_scrolls_with_trackpad_and_scrollbar(self) -> None:
        window = tk.Toplevel(self.root)
        self.addCleanup(window.destroy)
        window.geometry("760x300")
        view = ScriptsView(window, on_start=self.on_start_mock, on_cancel=self.on_cancel_mock,
                           on_retry=self.on_retry_mock)
        view.pack(fill=tk.BOTH, expand=True)
        view.set_run({
            "run_id": "test-run", "scenario": "full_diagnostics", "status": "succeeded",
            "targets": [
                {"device_id": f"phone-{i}", "status": "succeeded",
                 "result": {"status": "succeeded", "steps": [
                     {"id": step, "status": "succeeded"} for step in ("battery", "frame", "network")
                 ]}}
                for i in range(12)
            ],
        })
        self.root.update()
        canvas = view._canvas
        self.assertLess(canvas.yview()[1], 1)
        self.assertTrue(view._scrollbar.winfo_ismapped())
        report_label = view._run_report._lbl_run_status
        if self.root.tk.call("tk", "windowingsystem") == "aqua":
            before = canvas.yview()[0]
            try:
                report_label.event_generate("<TouchpadScroll>", delta=0xFFB0, x=2, y=2)
            except tk.TclError:
                pass  # Older Aqua Tk has no separate precise-scroll event.
            else:
                window.after(30, window.quit)
                window.mainloop()
                self.assertGreater(canvas.yview()[0], before)
        self.root.tk.call(view._scrollbar.cget("command"), "moveto", 1)
        self.root.update()
        self.assertEqual(canvas.yview()[1], 1)
        self.assertTrue(view._scrollbar.winfo_ismapped())

    # -------------------------------------------------------------------------
    # 2. Подтверждение области запуска (Scope confirmation)
    # -------------------------------------------------------------------------

    def test_scope_confirmation_required(self) -> None:
        targets = [
            {"device_id": "dev_01", "name": "A-01", "battery": 90},
            {"device_id": "dev_02", "name": "A-02", "battery": 75},
        ]
        self.view.set_targets(targets)

        # Без подтверждения запуск должен быть заблокирован
        self.assertFalse(self.view.is_scope_confirmed())
        self.assertEqual(str(self.view._btn_start.cget("state")), "disabled")

        # Попытка вызова start_run без подтверждения не вызывает on_start
        started = self.view.start_run()
        self.assertFalse(started)
        self.on_start_mock.assert_not_called()
        self.assertIn("Требуется подтверждение", self.view._lbl_confirm_warning.cget("text"))

        # После подтверждения кнопка активируется и запуск проходит успешно
        self.view.confirm_scope(True)
        self.assertTrue(self.view.is_scope_confirmed())
        self.assertEqual(str(self.view._btn_start.cget("state")), "normal")

        started = self.view.start_run()
        self.assertTrue(started)
        self.on_start_mock.assert_called_once_with(["dev_01", "dev_02"], 20)

    def test_scope_confirmation_resets_on_new_targets(self) -> None:
        """Смена целей должна сбрасывать подтверждение для безопасности."""
        self.view.set_targets([{"device_id": "dev_01"}])
        self.view.confirm_scope(True)
        self.assertTrue(self.view.is_scope_confirmed())

        # Задаем новые цели
        self.view.set_targets([{"device_id": "dev_02"}, {"device_id": "dev_03"}])

        # Подтверждение должно быть сброшено
        self.assertFalse(self.view.is_scope_confirmed())
        self.assertEqual(str(self.view._btn_start.cget("state")), "disabled")

    def test_start_blocked_when_no_targets(self) -> None:
        self.view.set_targets([])
        self.view.confirm_scope(True)
        started = self.view.start_run()
        self.assertFalse(started)
        self.on_start_mock.assert_not_called()

    # -------------------------------------------------------------------------
    # 3. Порог заряда батареи (0–100)
    # -------------------------------------------------------------------------

    def test_battery_threshold_setting_and_propagation(self) -> None:
        self.view.set_battery_threshold(45)
        self.assertEqual(self.view.get_battery_threshold(), 45)
        self.assertEqual(self.view._lbl_battery_val.cget("text"), "45%")

        # Граничные значения 0 и 100
        self.view.set_battery_threshold(0)
        self.assertEqual(self.view.get_battery_threshold(), 0)

        self.view.set_battery_threshold(100)
        self.assertEqual(self.view.get_battery_threshold(), 100)

        # Передача нового порога в коллбэк при старте
        self.view.set_targets([{"device_id": "dev_test"}])
        self.view.confirm_scope(True)
        self.view.start_run()
        self.on_start_mock.assert_called_with(["dev_test"], 100)

    def test_battery_threshold_invalid_values_raise(self) -> None:
        with self.assertRaises(ValueError):
            self.view.set_battery_threshold(-1)
        with self.assertRaises(ValueError):
            self.view.set_battery_threshold(101)
        with self.assertRaises(ValueError):
            self.view.set_battery_threshold("50")  # type: ignore

    # -------------------------------------------------------------------------
    # 4. Отмена во время работы (on_cancel)
    # -------------------------------------------------------------------------

    def test_cancel_button_during_and_after_run(self) -> None:
        # 1. До запуска кнопка Отмена отключена
        self.assertEqual(str(self.view._btn_cancel.cget("state")), "disabled")

        # 2. Во время выполнения (running) кнопка активна
        running_snap = {
            "run_id": "run_001",
            "status": "running",
            "targets": [
                {"device_id": "dev_01", "status": "running"},
                {"device_id": "dev_02", "status": "queued"},
            ],
        }
        self.view.set_run(running_snap)

        self.assertEqual(str(self.view._btn_cancel.cget("state")), "normal")

        # Нажатие на кнопку отмены
        self.view._btn_cancel.invoke()
        self.on_cancel_mock.assert_called_once()

        # 3. После завершения запуска кнопка Отмена снова отключена
        cancelled_snap = {
            "run_id": "run_001",
            "status": "cancelled",
            "targets": [
                {"device_id": "dev_01", "status": "cancelled"},
                {"device_id": "dev_02", "status": "cancelled"},
            ],
        }
        self.view.set_run(cancelled_snap)
        self.assertEqual(str(self.view._btn_cancel.cget("state")), "disabled")

    # -------------------------------------------------------------------------
    # 5. Адресный повтор для упавшего телефона (on_retry)
    # -------------------------------------------------------------------------

    def test_target_reporting_and_safe_retry(self) -> None:
        snapshot = {
            "run_id": "run_002",
            "status": "partial",
            "targets": [
                {
                    "device_id": "dev_ok",
                    "status": "succeeded",
                    "result": {
                        "step": "check_threshold",
                        "last_ok_step": "check_threshold",
                        "code": None,
                        "safe_retry": True,
                    },
                },
                {
                    "device_id": "dev_fail",
                    "status": "failed",
                    "result": {
                        "step": "check_threshold",
                        "last_ok_step": "battery",
                        "code": "BATTERY_LOW",
                        "safe_retry": True,
                    },
                },
                {
                    "device_id": "dev_unsafe",
                    "status": "failed",
                    "result": {
                        "step": "transport",
                        "last_ok_step": None,
                        "code": "USB_DISCONNECTED",
                        "safe_retry": False,  # Повтор запрещён
                    },
                },
            ],
        }
        self.view.set_run(snapshot)

        # Кнопка повтора должна быть создана для dev_fail (где safe_retry=True)
        self.assertIn("dev_fail", self.view._run_report._retry_buttons)
        btn_retry_fail = self.view._run_report._retry_buttons["dev_fail"]
        self.assertEqual(str(btn_retry_fail.cget("state")), "normal")

        # Для успешного устройства и устройства с safe_retry=False кнопки повтора нет
        self.assertNotIn("dev_ok", self.view._run_report._retry_buttons)
        self.assertNotIn("dev_unsafe", self.view._run_report._retry_buttons)

        # Вызов повтора через клик кнопки
        btn_retry_fail.invoke()
        self.on_retry_mock.assert_called_once_with("dev_fail")

        # Прямой вызов программного метода
        self.view.retry_target("dev_fail")
        self.assertEqual(self.on_retry_mock.call_count, 2)

    # -------------------------------------------------------------------------
    # 6. Частичный итог (выводится ТОЛЬКО после завершения ВСЕХ целей)
    # -------------------------------------------------------------------------

    def test_partial_summary_hidden_while_any_target_active(self) -> None:
        """Пока хотя бы одна цель не завершена, частичный итог скрыт."""
        partial_inprogress_snap = {
            "run_id": "run_003",
            "status": "running",
            "targets": [
                {
                    "device_id": "dev_01",
                    "status": "succeeded",
                    "result": {"safe_retry": True},
                },
                {
                    "device_id": "dev_02",
                    "status": "running",  # Еще выполняется!
                    "result": None,
                },
            ],
        }
        self.view.set_run(partial_inprogress_snap)

        # Частичный итог НЕ должен быть виден во время работы
        self.assertFalse(self.view.is_partial_summary_visible())

    def test_partial_summary_shown_strictly_after_all_targets_terminal(self) -> None:
        """После завершения всех целей частичный итог отображается."""
        all_terminal_partial_snap = {
            "run_id": "run_003",
            "status": "partial",
            "targets": [
                {
                    "device_id": "dev_01",
                    "status": "succeeded",
                    "result": {"last_ok_step": "check_threshold", "safe_retry": True},
                },
                {
                    "device_id": "dev_02",
                    "status": "failed",
                    "result": {
                        "step": "check_threshold",
                        "last_ok_step": "battery",
                        "code": "BATTERY_LOW",
                        "safe_retry": True,
                    },
                },
            ],
        }
        self.view.set_run(all_terminal_partial_snap)

        # Частичный итог должен отображаться
        self.assertTrue(self.view.is_partial_summary_visible())
        summary_text = self.view.get_partial_summary_text()
        self.assertIn("ЧАСТИЧНЫЙ ИТОГ", summary_text)
        self.assertIn("успешно 1", summary_text)
        self.assertIn("сбоев 1", summary_text)
        self.assertIn("Повторить только для этого телефона", summary_text)

    def test_full_success_terminal_summary(self) -> None:
        """При полном успехе отображается сообщение об успешном завершении."""
        full_success_snap = {
            "run_id": "run_004",
            "status": "succeeded",
            "targets": [
                {"device_id": "dev_01", "status": "succeeded", "result": {"safe_retry": True}},
                {"device_id": "dev_02", "status": "succeeded", "result": {"safe_retry": True}},
            ],
        }
        self.view.set_run(full_success_snap)

        self.assertTrue(self.view.is_partial_summary_visible())
        summary_text = self.view.get_partial_summary_text()
        self.assertIn("Все проверки успешно завершены", summary_text)

    # -------------------------------------------------------------------------
    # 7. Защита от 5-минутного зависания и быстрый отклик
    # -------------------------------------------------------------------------

    def test_no_hang_fast_execution(self) -> None:
        """Проверяет, что операции компонента выполняются мгновенно без зависаний."""
        start_time = time.monotonic()

        # Выполняем цепочку действий
        self.view.set_targets([{"device_id": f"dev_{i}"} for i in range(10)])
        self.view.set_battery_threshold(35)
        self.view.confirm_scope(True)
        self.view.start_run()

        # Симулируем серию обновлений снимка
        for step in range(3):
            snap = {
                "run_id": f"run_fast_{step}",
                "status": "running" if step < 2 else "partial",
                "targets": [
                    {
                        "device_id": f"dev_{i}",
                        "status": "succeeded" if i % 2 == 0 else "failed",
                        "result": {
                            "step": "check_threshold",
                            "last_ok_step": "battery",
                            "code": "BATTERY_LOW",
                            "safe_retry": True,
                        },
                    }
                    for i in range(10)
                ],
            }
            self.view.set_run(snap)

        elapsed = time.monotonic() - start_time
        # Тест должен завершаться значительно быстрее 2 секунд (ни в коем случае не 5 минут)
        self.assertLess(elapsed, 2.0, f"Операции компонента заняли слишком много времени: {elapsed:.2f}с")


if __name__ == "__main__":
    unittest.main()
