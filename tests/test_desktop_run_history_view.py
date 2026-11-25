"""Тесты для виджета «История запусков» (RunHistoryView).

Проверяет:
- пустое состояние и отображение ошибок;
- порядок записей (новые первыми);
- выбор строки и сохранение выделения по run_id при обновлении;
- открытие отчёта по Enter и двойному клику;
- точный вызов on_open с идентификатором выбранного запуска;
- работу кнопок «Обновить» (on_refresh) и «Ещё» (on_load_more, has_more);
- мгновенный отклик без внешних автокликов и зависаний.
"""

from __future__ import annotations

from datetime import datetime
import gc
import time
import tkinter as tk
from types import SimpleNamespace
from unittest.mock import MagicMock, patch
import unittest

from desktop.run_history_view import RunHistoryView, _format_local_time, _plural_devices


class TestHelpers(unittest.TestCase):
    """Тесты форматирования вспомогательных функций."""

    def test_format_local_time(self) -> None:
        self.assertEqual(_format_local_time(None), "—")
        # 1700000000000 мс = 2023-11-14 UTC
        res = _format_local_time(1700000000000)
        self.assertTrue(len(res) >= 10)
        self.assertIn(":", res)
        self.assertEqual(_format_local_time(1000), datetime.fromtimestamp(1).strftime("%Y-%m-%d %H:%M:%S"))

    def test_plural_devices(self) -> None:
        self.assertEqual(_plural_devices(1), "1 устройство")
        self.assertEqual(_plural_devices(2), "2 устройства")
        self.assertEqual(_plural_devices(4), "4 устройства")
        self.assertEqual(_plural_devices(5), "5 устройств")
        self.assertEqual(_plural_devices(11), "11 устройств")
        self.assertEqual(_plural_devices(21), "21 устройство")


class TestRunHistoryView(unittest.TestCase):
    """Комплексные тесты компонента RunHistoryView."""

    @classmethod
    def setUpClass(cls) -> None:
        try:
            cls.root = tk.Tk()
        except tk.TclError as exc:
            raise unittest.SkipTest("Графический дисплей недоступен") from exc
        cls.addClassCleanup(cls.root.destroy)
        cls.root.withdraw()

    def setUp(self) -> None:
        self.on_open_mock = MagicMock()
        self.on_refresh_mock = MagicMock()
        self.on_load_more_mock = MagicMock()

        self.view = RunHistoryView(
            self.root,
            on_open=self.on_open_mock,
            on_refresh=self.on_refresh_mock,
            on_load_more=self.on_load_more_mock,
        )
        self.view.pack()

    def tearDown(self) -> None:
        self.view.destroy()
        del self.view
        gc.collect()

    # -------------------------------------------------------------------------
    # 1. Пустое состояние и ошибки
    # -------------------------------------------------------------------------

    def test_empty_state_display(self) -> None:
        self.view.set_runs([])

        self.assertTrue(self.view.is_empty_state_visible())
        self.assertFalse(self.view.is_error_visible())
        self.assertIsNone(self.view.get_selected_run_id())
        self.assertEqual(str(self.view._btn_open.cget("state")), "disabled")
        self.assertFalse(self.view.is_load_more_visible())

    def test_set_error_and_retry(self) -> None:
        self.view.set_error("Диск недоступен для чтения")

        self.assertTrue(self.view.is_error_visible())
        self.assertIn("Диск недоступен", self.view.get_error_message())

        # Клик по кнопке повтора в плашке ошибки вызывает on_refresh
        self.view._btn_retry_error.invoke()
        self.on_refresh_mock.assert_called_once()

        # Успешная установка записей очищает ошибку
        self.view.set_runs([
            {
                "run_id": "run-001",
                "scenario": "readiness",
                "status": "succeeded",
                "created_at": 1700000000000,
                "target_count": 2,
            }
        ])
        self.assertFalse(self.view.is_error_visible())
        self.assertFalse(self.view.is_empty_state_visible())

    # -------------------------------------------------------------------------
    # 2. Порядок записей (новые первыми)
    # -------------------------------------------------------------------------

    def test_newest_runs_first_order(self) -> None:
        # Подаем список в произвольном хронологическом порядке
        raw_runs = [
            {"run_id": "run-old", "scenario": "smoke", "status": "failed", "created_at": 1000, "target_count": 1},
            {"run_id": "run-new", "scenario": "readiness", "status": "succeeded", "created_at": 3000, "target_count": 2},
            {"run_id": "run-mid", "scenario": "readiness", "status": "partial", "created_at": 2000, "target_count": 3},
        ]
        self.view.set_runs(raw_runs)

        displayed = self.view.get_displayed_runs()
        self.assertEqual([r["run_id"] for r in displayed], ["run-new", "run-mid", "run-old"])

        # Проверяем также порядок элементов в ttk.Treeview
        tree_children = self.view.tree.get_children()
        self.assertEqual(list(tree_children), ["run-new", "run-mid", "run-old"])

    # -------------------------------------------------------------------------
    # 3. Выбор строки и сохранение выделения при обновлении
    # -------------------------------------------------------------------------

    def test_selection_and_persistence_on_update(self) -> None:
        runs = [
            {"run_id": "run-001", "scenario": "readiness", "status": "succeeded", "created_at": 1000, "target_count": 1},
            {"run_id": "run-002", "scenario": "readiness", "status": "failed", "created_at": 2000, "target_count": 2},
        ]
        self.view.set_runs(runs)

        # Выбираем run-002
        selected = self.view.select_run("run-002")
        self.assertTrue(selected)
        self.assertEqual(self.view.get_selected_run_id(), "run-002")
        self.assertEqual(str(self.view._btn_open.cget("state")), "normal")

        # Обновляем список, добавляя новую верхнюю запись (run-003)
        updated_runs = [
            {"run_id": "run-003", "scenario": "readiness", "status": "running", "created_at": 3000, "target_count": 1},
            {"run_id": "run-002", "scenario": "readiness", "status": "failed", "created_at": 2000, "target_count": 2},
            {"run_id": "run-001", "scenario": "readiness", "status": "succeeded", "created_at": 1000, "target_count": 1},
        ]
        self.view.set_runs(updated_runs)

        # Выделение на run-002 должно сохраниться
        self.assertEqual(self.view.get_selected_run_id(), "run-002")

        # Если обновленный список больше не содержит run-002, выделение сбрасывается
        disjoint_runs = [
            {"run_id": "run-999", "scenario": "smoke", "status": "succeeded", "created_at": 5000, "target_count": 1}
        ]
        self.view.set_runs(disjoint_runs)
        self.assertIsNone(self.view.get_selected_run_id())
        self.assertEqual(str(self.view._btn_open.cget("state")), "disabled")

    # -------------------------------------------------------------------------
    # 4. Открытие отчёта: точный вызов on_open, Enter и двойной клик
    # -------------------------------------------------------------------------

    def test_open_selected_run_via_button(self) -> None:
        self.view.set_runs([
            {"run_id": "run-target", "scenario": "readiness", "status": "succeeded", "created_at": 1000, "target_count": 1}
        ])
        self.view.select_run("run-target")

        self.view._btn_open.invoke()
        self.on_open_mock.assert_called_once_with("run-target")

    def test_open_via_enter_key(self) -> None:
        self.view.set_runs([
            {"run_id": "run-key", "scenario": "readiness", "status": "succeeded", "created_at": 1000, "target_count": 1}
        ])
        self.view.select_run("run-key")

        # Проверяем наличие привязки клавиши Return
        self.assertTrue(self.view.tree.bind("<Return>"))

        # Вызываем обработчик события нажатия Enter
        self.view._on_tree_return(None)
        self.on_open_mock.assert_called_once_with("run-key")

    def test_open_via_double_click(self) -> None:
        self.view.set_runs([
            {"run_id": "run-click", "scenario": "readiness", "status": "succeeded", "created_at": 1000, "target_count": 1}
        ])
        self.assertTrue(self.view.tree.bind("<Double-1>"))

        event = SimpleNamespace(x=10, y=20)
        with patch.object(self.view.tree, "identify_region", return_value="heading"):
            self.view._on_tree_double_click(event)
        self.on_open_mock.assert_not_called()
        with (
            patch.object(self.view.tree, "identify_region", return_value="cell"),
            patch.object(self.view.tree, "identify_row", return_value="run-click"),
        ):
            self.view._on_tree_double_click(event)
        self.on_open_mock.assert_called_once_with("run-click")

    # -------------------------------------------------------------------------
    # 5. Обновление и пагинация (on_refresh, on_load_more, has_more)
    # -------------------------------------------------------------------------

    def test_refresh_button_triggers_callback(self) -> None:
        self.view._btn_refresh.invoke()
        self.on_refresh_mock.assert_called_once()

    def test_load_more_visibility_and_callback(self) -> None:
        # При has_more=False кнопка «Ещё» скрыта
        self.view.set_runs([
            {"run_id": "run-1", "scenario": "readiness", "status": "succeeded", "created_at": 1000, "target_count": 1}
        ], has_more=False)
        self.assertFalse(self.view.is_load_more_visible())

        # При has_more=True кнопка «Ещё» отображается
        self.view.set_runs([
            {"run_id": "run-1", "scenario": "readiness", "status": "succeeded", "created_at": 1000, "target_count": 1}
        ], has_more=True)
        self.assertTrue(self.view.is_load_more_visible())

        # Клик по кнопке «Ещё» вызывает on_load_more
        self.view._btn_load_more.invoke()
        self.on_load_more_mock.assert_called_once()

    # -------------------------------------------------------------------------
    # 6. Быстродействие без зависаний
    # -------------------------------------------------------------------------

    def test_no_hang_fast_execution(self) -> None:
        """Проверяет быстрое выполнение без зависаний и автокликов."""
        start = time.monotonic()

        data = [
            {"run_id": f"run_{i}", "scenario": "readiness", "status": "succeeded", "created_at": i * 1000, "target_count": i}
            for i in range(50)
        ]
        self.view.set_runs(data, has_more=True)
        self.view.select_run("run_25")
        self.view.open_selected_run()
        self.view._handle_refresh()
        self.view._handle_load_more()

        elapsed = time.monotonic() - start
        self.assertLess(elapsed, 2.0, f"Операции истории запусков заняли слишком много времени: {elapsed:.2f}с")


if __name__ == "__main__":
    unittest.main()
