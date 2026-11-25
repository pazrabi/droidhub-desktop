"""Тесты для стендового бенчмарка отзывчивости ParkView (scripts/benchmark_desktop_park.py).

Проверяют:
1. Генерацию синтетических снимков устройств (уникальность ID, поля, корректность данных).
2. Вычисление статистических показателей (p50, p95, max, min, mean).
3. Работу стендового исполнителя ParkBenchmarkRunner на реальном Tk (включая проверку
   сохранения состава группы, статуса «Нет связи» и стабильного ID при обрыве).
4. Разбор аргументов командной строки (--quick, --counts, --repeats, --json, --output).
5. Форматирование консольного отчёта с явным указанием синтетического прогона без видео.
6. Обработку отсутствия графической сессии (понятное сообщение об ошибке, код возврата 1).
7. Запись JSON-отчёта на диск при указании --output.
"""

from __future__ import annotations

import json
from pathlib import Path
import tempfile
import tkinter as tk
import unittest
from unittest.mock import patch

from scripts.benchmark_desktop_park import (
    DEFAULT_COUNTS,
    DEFAULT_REPEATS,
    DEFAULT_WARMUP,
    QUICK_REPEATS,
    QUICK_WARMUP,
    ParkBenchmarkRunner,
    calculate_percentile,
    calculate_stats,
    can_initialize_tk,
    format_text_report,
    generate_synthetic_devices,
    main,
    parse_args,
    run_benchmark_suite,
)


class TestSyntheticDataAndStats(unittest.TestCase):
    """Тесты генератора данных и расчёта статистических показателей."""

    def test_generate_synthetic_devices_counts_and_fields(self) -> None:
        for count in (2, 5, 10):
            devs = generate_synthetic_devices(count)
            self.assertEqual(len(devs), count)
            ids = [d["device_id"] for d in devs]
            self.assertEqual(len(ids), len(set(ids)), "Идентификаторы должны быть уникальными")
            for d in devs:
                self.assertTrue(d["device_id"].startswith("SYNTH_DEV_"))
                self.assertTrue(bool(d["name"]))
                self.assertTrue(bool(d["model"]))
                self.assertEqual(d["status"], "Готов · USB")
                self.assertGreaterEqual(d["battery"], 0)
                self.assertLessEqual(d["battery"], 100)
                self.assertTrue(bool(d["last_seen"]))

    def test_calculate_percentile_empty_and_single(self) -> None:
        self.assertEqual(calculate_percentile([], 50.0), 0.0)
        self.assertEqual(calculate_percentile([42.5], 50.0), 42.5)
        self.assertEqual(calculate_percentile([42.5], 95.0), 42.5)

    def test_calculate_percentile_known_values(self) -> None:
        samples = [10.0, 20.0, 30.0, 40.0, 50.0]
        p50 = calculate_percentile(samples, 50.0)
        self.assertAlmostEqual(p50, 30.0, places=3)
        p0 = calculate_percentile(samples, 0.0)
        self.assertAlmostEqual(p0, 10.0, places=3)
        p100 = calculate_percentile(samples, 100.0)
        self.assertAlmostEqual(p100, 50.0, places=3)

    def test_calculate_stats_structure_and_values(self) -> None:
        raw = [5.0, 1.0, 3.0, 4.0, 2.0]
        stats = calculate_stats(raw)
        self.assertEqual(stats["count"], 5)
        self.assertEqual(stats["min"], 1.0)
        self.assertEqual(stats["max"], 5.0)
        self.assertEqual(stats["p50"], 3.0)
        self.assertEqual(stats["mean"], 3.0)
        self.assertGreaterEqual(stats["p95"], 4.5)

    def test_calculate_stats_empty(self) -> None:
        stats = calculate_stats([])
        self.assertEqual(stats["count"], 0)
        self.assertEqual(stats["p50"], 0.0)
        self.assertEqual(stats["max"], 0.0)


class TestBenchmarkRunnerAndCorrectness(unittest.TestCase):
    """Интеграционные тесты бекнчмарка ParkView на реальном Tkinter."""

    @classmethod
    def setUpClass(cls) -> None:
        can_tk, _ = can_initialize_tk()
        if not can_tk:
            raise unittest.SkipTest("Графический дисплей Tk недоступен в текущей среде")

    def setUp(self) -> None:
        self.root = tk.Tk()
        self.root.withdraw()
        self.root.geometry("940x540")
        self.runner = ParkBenchmarkRunner(self.root, repeats=3, warmup=1)

    def tearDown(self) -> None:
        self.runner.cleanup()
        try:
            self.root.destroy()
        except Exception:
            pass

    def test_runner_executes_all_operations_and_checks_correctness(self) -> None:
        res = self.runner.run_for_count(2)
        self.assertEqual(res["device_count"], 2)

        ops = res["operations"]
        for op in ("render_update", "search_filter", "select_row", "select_group", "usb_disconnect"):
            self.assertIn(op, ops)
            st = ops[op]
            self.assertEqual(st["count"], 3)
            self.assertGreater(st["p50"], 0.0)
            self.assertGreater(st["p95"], 0.0)
            self.assertGreaterEqual(st["max"], st["p50"])

        # Проверка требований по обрыву USB:
        corr = res["correctness"]
        self.assertTrue(corr["retained_in_devices"], "Телефон должен сохраняться в _devices")
        self.assertTrue(corr["status_is_no_connection"], "Статус должен перейти в «Нет связи»")
        self.assertTrue(corr["retained_in_group_members"], "Телефон должен оставаться в составе группы")
        self.assertTrue(corr["selection_tracked_by_stable_id"], "Выбор должен сохраняться по стабильному ID")
        self.assertTrue(corr["reconnect_restores_ready"], "Возврат снимка должен восстановить статус «Готов · USB»")


class TestBenchmarkCLIAndReporting(unittest.TestCase):
    """Тесты аргументов командной строки, отчётов и экспорта в JSON."""

    def test_parse_args_defaults(self) -> None:
        args = parse_args([])
        self.assertEqual(args.counts, "2,5,10")
        self.assertEqual(args.repeats, DEFAULT_REPEATS)
        self.assertEqual(args.warmup, DEFAULT_WARMUP)
        self.assertFalse(args.quick)
        self.assertFalse(args.json_output)
        self.assertIsNone(args.output)

    def test_parse_args_custom(self) -> None:
        args = parse_args(["--quick", "--counts", "3,7", "--json", "--output", "out.json"])
        self.assertTrue(args.quick)
        self.assertEqual(args.counts, "3,7")
        self.assertTrue(args.json_output)
        self.assertEqual(args.output, Path("out.json"))

    def test_format_text_report_contains_required_metadata(self) -> None:
        sample_report = {
            "timestamp": "2026-11-19 12:00:00",
            "environment": {"python_version": "3.12.0", "tk_version": "Tk 8.6.16", "platform": "darwin"},
            "benchmark_profile": {
                "synthetic": True,
                "video_active": False,
                "repeats": 30,
                "warmup": 5,
                "target_budget_ms": 150.0,
            },
            "results": [
                {
                    "device_count": 2,
                    "operations": {
                        "render_update": {"count": 30, "p50": 0.15, "p95": 0.25, "max": 0.4},
                        "search_filter": {"count": 30, "p50": 0.12, "p95": 0.18, "max": 0.3},
                        "select_row": {"count": 30, "p50": 0.08, "p95": 0.10, "max": 0.15},
                        "select_group": {"count": 30, "p50": 0.11, "p95": 0.14, "max": 0.2},
                        "usb_disconnect": {"count": 30, "p50": 0.20, "p95": 0.35, "max": 0.6},
                    },
                    "correctness": {
                        "retained_in_devices": True,
                        "status_is_no_connection": True,
                        "retained_in_group_members": True,
                        "selection_tracked_by_stable_id": True,
                        "reconnect_restores_ready": True,
                    },
                }
            ],
        }
        text = format_text_report(sample_report)
        self.assertIn("СИНТЕТИЧЕСКИЙ ПРОГОН БЕЗ ВИДЕО", text)
        self.assertIn("root.update()", text)
        self.assertIn("Повторов: 30", text)
        self.assertIn("p50 (мс)", text)
        self.assertIn("p95 (мс)", text)
        self.assertIn("В списке=✓", text)
        self.assertIn("Статус «Нет связи»=✓", text)
        self.assertIn("В группе=✓", text)
        self.assertIn("УСПЕХ: Все операции укладываются в норматив отклика p95 ≤ 150 мс.", text)

    def test_main_missing_gui_reports_clear_error(self) -> None:
        with patch("scripts.benchmark_desktop_park.tk.Tk", side_effect=tk.TclError("No $DISPLAY")):
            with patch("sys.stderr") as mock_err:
                ret = main(["--quick"])
                self.assertEqual(ret, 1)

    def test_main_quick_execution_and_file_output(self) -> None:
        can_tk, _ = can_initialize_tk()
        if not can_tk:
            raise unittest.SkipTest("Графический дисплей Tk недоступен в текущей среде")

        with tempfile.TemporaryDirectory() as tmp_dir:
            out_file = Path(tmp_dir) / "bench.json"
            ret = main(["--quick", "--counts", "2", "--output", str(out_file)])
            self.assertEqual(ret, 0)
            self.assertTrue(out_file.exists())
            data = json.loads(out_file.read_text(encoding="utf-8"))
            self.assertTrue(data["benchmark_profile"]["synthetic"])
            self.assertTrue(data["benchmark_profile"]["visible_window"])
            self.assertEqual(data["benchmark_profile"]["repeats"], QUICK_REPEATS)
            self.assertEqual(len(data["results"]), 1)
            self.assertEqual(data["results"][0]["device_count"], 2)


if __name__ == "__main__":
    unittest.main()
