"""Тесты для регистратора USB-пилота (scripts/record_desktop_pilot.py).

Проверяют:
1. Запись короткого прогона на имитаторах и чтение результата отчётчиком desktop_pilot_soak_report.py.
2. Корректную обработку отмены (Ctrl+C / KeyboardInterrupt) с записью shutdown.
3. Дедупликацию повторяющихся результатов (один запуск учитывается строго один раз).
4. Обнаружение потери наблюдаемого процесса (смерть Desktop PID учитывается как crash).
5. Обнаружение потерянных запусков (запуск, отсутствующий в SQLite, учитывается в lost_runs).
6. Отслеживание переходов USB (disconnect -> reconnect формируют полный цикл).
7. Эксклюзивное создание выходного файла (отказ при существующем файле).
8. Проверку совпадения списка устройств и подтверждения (--device vs --confirm).
9. Отсутствие серийных номеров, токенов и сырого вывода ADB в экспортируемом JSONL.
10. Монотонность поля elapsed_sec по всем записям.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import selectors
import subprocess
import sys
import tempfile
import threading
import time
from typing import Callable
import unittest
from unittest import mock

from scripts.desktop_pilot_soak_report import parse_soak_file, parse_soak_records
from scripts.record_desktop_pilot import (
    PilotRecorder,
    UsbPollResult,
    check_usb_device_state,
    get_process_rss_mb,
    get_process_start_time,
    get_remaining_children_count,
    is_process_alive,
    main,
    parse_args,
    reserve_sqlite_database,
    validate_database_path,
    validate_output_path,
)


class TestPilotRecorder(unittest.TestCase):
    """Интеграционные и модульные тесты функциональности регистратора пилота."""

    def setUp(self) -> None:
        self.tmp_dir = tempfile.TemporaryDirectory()
        self.db_path = Path(self.tmp_dir.name) / "test_runs.sqlite3"
        self.output_jsonl = Path(self.tmp_dir.name) / "output_pilot.jsonl"
        self.target_serials = ["DEVICE_SERIAL_A", "DEVICE_SERIAL_B"]

    def tearDown(self) -> None:
        self.tmp_dir.cleanup()

    def _cleanup_subprocess(self, proc: subprocess.Popen[str]) -> None:
        """Гарантированно завершает дочерний процесс и закрывает его каналы."""
        try:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=5.0)
        finally:
            for stream in (proc.stdin, proc.stdout):
                if stream is not None:
                    stream.close()

    def _start_ready_subprocess(self, script: str, *, timeout: float = 5.0) -> subprocess.Popen[str]:
        """Запускает дочерний процесс и детерминированно ждёт сигнала готовности 'ready'."""
        proc = subprocess.Popen(
            [sys.executable, "-c", script],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        self.addCleanup(self._cleanup_subprocess, proc)

        assert proc.stdout is not None
        selector = selectors.DefaultSelector()
        try:
            selector.register(proc.stdout, selectors.EVENT_READ)
            deadline = time.monotonic() + timeout
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("Дочерний процесс не подтвердил готовность до истечения дедлайна")
                events = selector.select(timeout=remaining)
                if not events:
                    raise TimeoutError("Дочерний процесс не подтвердил готовность до истечения дедлайна")
                line = proc.stdout.readline()
                if not line:
                    raise AssertionError(
                        f"Дочерний процесс завершился до сигнала готовности (код={proc.poll()})"
                    )
                if line.strip() == "ready":
                    return proc
        finally:
            selector.close()

    def _run_with_shutdown_action(self, recorder: PilotRecorder, action: Callable[[], None]):
        """Выполняет действие при входе в фазу ожидания закрытия."""
        wait_for_shutdown = recorder._wait_for_desktop_shutdown

        def synchronized_wait():
            action()
            return wait_for_shutdown()

        with mock.patch.object(recorder, "_wait_for_desktop_shutdown", side_effect=synchronized_wait) as wait:
            summary = recorder.run()
        wait.assert_called_once()
        return summary

    def test_short_run_recording_and_soak_report_reading(self) -> None:
        """Короткий прогон на имитаторах и прямое чтение отчётчиком soak_report."""
        fake_run_id = "run-uuid-12345"
        mock_report = {
            "run_id": fake_run_id,
            "scenario": "usb_diagnostics",
            "status": "succeeded",
            "targets": [
                {"device_id": "DEVICE_SERIAL_A", "status": "succeeded"},
                {"device_id": "DEVICE_SERIAL_B", "status": "succeeded"},
            ],
        }

        mock_db_store = {
            fake_run_id: {
                "run_id": fake_run_id,
                "scenario": "usb_diagnostics",
                "status": "succeeded",
                "targets": mock_report["targets"],
            }
        }

        usb_states = [True, False, True]  # Начало: connected -> disconnect -> reconnect

        def mock_check_usb(serial: str) -> bool:
            if usb_states:
                return usb_states.pop(0)
            return True

        rss_samples = [145.5, 146.0, 146.8]

        def mock_get_rss(_pid: int) -> float:
            return rss_samples.pop(0) if rss_samples else 147.0

        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=99999,
                runs_limit=1,
                max_duration_sec=10.0,
                sample_interval=0.01,
                run_diagnostics_fn=lambda *a, **kw: mock_report,
                get_run_fn=lambda _path, rid: mock_db_store.get(rid),
                check_usb_fn=mock_check_usb,
                get_rss_fn=mock_get_rss,
                is_alive_fn=lambda _pid: True,
                get_children_fn=lambda _pid: 0,
            )
            summary = recorder.run()

        self.assertEqual(summary["runs_recorded"], 1)
        self.assertEqual(summary["crashes"], 0)
        self.assertEqual(summary["lost_runs"], 0)
        self.assertEqual(summary["remaining_children"], 0)
        self.assertFalse(summary["interrupted"])

        # Проверяем прямое чтение отчётчиком soak_report
        soak_rep = parse_soak_file(self.output_jsonl, warmup_sec=0.0)
        self.assertTrue(soak_rep.input_completeness.has_start)
        self.assertTrue(soak_rep.input_completeness.has_shutdown)
        self.assertTrue(soak_rep.input_completeness.is_shutdown_final)
        self.assertEqual(soak_rep.runs.total_runs, 1)
        self.assertEqual(soak_rep.runs.succeeded_runs, 1)
        self.assertEqual(soak_rep.cycles.full_cycles, 1)
        self.assertGreater(soak_rep.rss.post_warmup_samples_count, 0)
        self.assertEqual(soak_rep.shutdown.crashes, 0)
        self.assertEqual(soak_rep.shutdown.lost_runs, 0)
        self.assertEqual(soak_rep.shutdown.remaining_children, 0)

    def test_interruption_saves_valid_shutdown(self) -> None:
        """Прерывание по KeyboardInterrupt при подтверждённом результате сохраняет запись shutdown."""
        mock_report = {"run_id": "r-interrupt-ok", "status": "succeeded"}
        db_store = {"r-interrupt-ok": {"run_id": "r-interrupt-ok", "status": "succeeded"}}

        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=12345,
                runs_limit=10,
                max_duration_sec=300.0,
                run_diagnostics_fn=lambda *a, **kw: mock_report,
                get_run_fn=lambda _p, rid: db_store.get(rid),
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 120.0,
                is_alive_fn=lambda _p: True,
                get_children_fn=lambda _p: 0,
            )
            # Симулируем сигнал отмены в ходе работы
            recorder.interrupted = True
            summary = recorder.run()

        self.assertTrue(summary["interrupted"])
        # Читаем результат отчётчиком
        soak_rep = parse_soak_file(self.output_jsonl, warmup_sec=0.0)
        self.assertTrue(soak_rep.input_completeness.is_complete)
        self.assertTrue(soak_rep.input_completeness.has_shutdown)
        self.assertEqual(soak_rep.runs.total_runs, 0)

    def test_duplicate_run_results_recorded_once(self) -> None:
        """Один и тот же запуск при повторном возврате учитывается ровно один раз."""
        dup_run_id = "run-duplicate-999"
        report = {"run_id": dup_run_id, "status": "succeeded"}
        call_count = 0

        def mock_run_twice(*_a, **_kw):
            nonlocal call_count
            call_count += 1
            return report

        db_store = {dup_run_id: {"run_id": dup_run_id, "status": "succeeded"}}

        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                runs_limit=1,
                max_duration_sec=5.0,
                run_diagnostics_fn=mock_run_twice,
                get_run_fn=lambda _p, rid: db_store.get(rid),
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: None,
                is_alive_fn=lambda _p: False,
                get_children_fn=lambda _p: 0,
            )
            recorder.run()

        lines = self.output_jsonl.read_text(encoding="utf-8").strip().splitlines()
        run_records = [json.loads(l) for l in lines if json.loads(l).get("type") == "run"]
        self.assertEqual(len(run_records), 1, "Запуск должен быть записан ровно один раз")

    def test_loss_of_observed_desktop_process(self) -> None:
        """Смерть процесса Desktop во время работы фиксируется как crash."""
        liveness_sequence = [True, False]  # Был жив при старте, затем умер в цикле

        def mock_is_alive(_pid: int) -> bool:
            if liveness_sequence:
                return liveness_sequence.pop(0)
            return False

        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=7777,
                runs_limit=1,
                max_duration_sec=5.0,
                run_diagnostics_fn=lambda *a, **kw: {"run_id": "r1", "status": "succeeded"},
                get_run_fn=lambda _p, rid: {"run_id": rid, "status": "succeeded"},
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 180.0,
                is_alive_fn=mock_is_alive,
                get_children_fn=lambda _p: 0,
            )
            summary = recorder.run()

        self.assertGreaterEqual(summary["crashes"], 1)
        soak_rep = parse_soak_file(self.output_jsonl, warmup_sec=0.0)
        self.assertGreaterEqual(soak_rep.shutdown.crashes, 1)

    def test_lost_runs_counted_when_sqlite_missing_record(self) -> None:
        """Если запуск не сохранился в базе данных SQLite, он учитывается в lost_runs."""
        ghost_run_id = "ghost-run-000"

        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                runs_limit=1,
                max_duration_sec=5.0,
                run_diagnostics_fn=lambda *a, **kw: {"run_id": ghost_run_id, "status": "succeeded"},
                get_run_fn=lambda _p, _rid: None,  # В базе SQLite записи нет!
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: None,
                is_alive_fn=lambda _p: False,
                get_children_fn=lambda _p: 0,
            )
            summary = recorder.run()

        self.assertEqual(summary["lost_runs"], 1)
        self.assertEqual(summary["runs_recorded"], 0)
        soak_rep = parse_soak_file(self.output_jsonl, warmup_sec=0.0)
        self.assertEqual(soak_rep.shutdown.lost_runs, 1)
        self.assertEqual(soak_rep.runs.total_runs, 0)

    def test_no_serial_or_tokens_or_adb_leaks_in_jsonl(self) -> None:
        """В JSONL отсутствуют серийные номера, токены и сырой вывод команд."""
        secret_serial = "SPECIAL_SECRET_SERIAL_XYZ"
        secret_token = "BEARER_TOKEN_SECRET_123"

        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=[secret_serial],
                track_device=secret_serial,
                desktop_pid=9999,
                runs_limit=1,
                max_duration_sec=5.0,
                run_diagnostics_fn=lambda *a, **kw: {"run_id": "r1", "status": "succeeded", "serial": secret_serial, "token": secret_token},
                get_run_fn=lambda _p, rid: {"run_id": rid, "status": "succeeded", "serial": secret_serial},
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 150.0,
                is_alive_fn=lambda _p: True,
                get_children_fn=lambda _p: 0,
            )
            recorder.run()

        raw_content = self.output_jsonl.read_text(encoding="utf-8")
        self.assertNotIn(secret_serial, raw_content, "Серийный номер не должен попадать в JSONL")
        self.assertNotIn(secret_token, raw_content, "Токен не должен попадать в JSONL")
        self.assertNotIn("adb", raw_content.lower())
        self.assertNotIn("screencap", raw_content.lower())

    def test_monotonic_elapsed_sec(self) -> None:
        """Поле elapsed_sec строго монотонно не убывает от начала до конца."""
        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device=self.target_serials[0],
                desktop_pid=None,
                runs_limit=2,
                max_duration_sec=5.0,
                run_diagnostics_fn=lambda *a, **kw: {"run_id": f"r-{time.monotonic()}", "status": "succeeded"},
                get_run_fn=lambda _p, rid: {"run_id": rid, "status": "succeeded"},
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: None,
                is_alive_fn=lambda _p: False,
                get_children_fn=lambda _p: 0,
            )
            recorder.run()

        lines = [json.loads(l) for l in self.output_jsonl.read_text(encoding="utf-8").strip().splitlines()]
        self.assertGreater(len(lines), 1)
        prev = 0.0
        for entry in lines:
            cur = entry["elapsed_sec"]
            self.assertGreaterEqual(cur, prev, f"Монотонность нарушена: {cur} < {prev}")
            prev = cur

    def test_exclusive_output_creation_failure(self) -> None:
        """Если выходной файл уже существует, регистратор не перезаписывает его."""
        self.output_jsonl.write_text("existing content\n", encoding="utf-8")
        ret = main([
            "--database", str(self.db_path),
            "--output", str(self.output_jsonl),
            "--device", "DEV_1",
            "--confirm", "DEV_1",
            "--quick",
        ])
        self.assertEqual(ret, 1)
        # Содержимое файла не должно измениться
        self.assertEqual(self.output_jsonl.read_text(encoding="utf-8"), "existing content\n")

    def test_confirm_mismatch_failure(self) -> None:
        """Если подтверждение не совпадает с устройствами, регистратор прерывает запуск."""
        ret = main([
            "--database", str(self.db_path),
            "--output", str(self.output_jsonl),
            "--device", "DEV_1", "DEV_2",
            "--confirm", "DEV_1", "DEV_OTHER",
            "--quick",
        ])
        self.assertEqual(ret, 1)
        self.assertFalse(self.output_jsonl.exists())

    def test_cli_quick_mode_mock_execution(self) -> None:
        """Прогон CLI в режиме --quick со всеми переданными заглушками."""
        mock_report = {"run_id": "cli-run-1", "status": "succeeded"}
        mock_db = {"cli-run-1": {"run_id": "cli-run-1", "status": "succeeded"}}

        ret = main(
            [
                "--database", str(self.db_path),
                "--output", str(self.output_jsonl),
                "--device", "D1",
                "--confirm", "D1",
                "--quick",
            ],
            run_diagnostics_fn=lambda *a, **kw: mock_report,
            get_run_fn=lambda _p, rid: mock_db.get(rid),
            check_usb_fn=lambda _s: True,
            get_rss_fn=lambda _p: 160.0,
            is_alive_fn=lambda _p: True,
            get_children_fn=lambda _p: 0,
        )
        self.assertEqual(ret, 0)
        self.assertTrue(self.output_jsonl.exists())
        soak_rep = parse_soak_file(self.output_jsonl, warmup_sec=0.0)
        self.assertTrue(soak_rep.input_completeness.is_complete)
        self.assertEqual(soak_rep.runs.total_runs, 1)

    def test_end_to_end_cli_subprocess_report(self) -> None:
        """Сквозной запуск scripts/desktop_pilot_soak_report.py на сформированном JSONL."""
        import subprocess
        import sys

        mock_report = {"run_id": "cli-e2e-run", "status": "succeeded"}
        mock_db = {"cli-e2e-run": {"run_id": "cli-e2e-run", "status": "succeeded"}}

        ret = main(
            [
                "--database", str(self.db_path),
                "--output", str(self.output_jsonl),
                "--device", "DEV_XYZ",
                "--confirm", "DEV_XYZ",
                "--quick",
            ],
            run_diagnostics_fn=lambda *a, **kw: mock_report,
            get_run_fn=lambda _p, rid: mock_db.get(rid),
            check_usb_fn=lambda _s: True,
            get_rss_fn=lambda _p: 165.2,
            is_alive_fn=lambda _p: True,
            get_children_fn=lambda _p: 0,
        )
        self.assertEqual(ret, 0)

        # Вызов scripts/desktop_pilot_soak_report.py через subprocess
        cli_res = subprocess.run(
            [
                sys.executable,
                "scripts/desktop_pilot_soak_report.py",
                str(self.output_jsonl),
                "--warmup-sec", "0",
                "--json",
            ],
            capture_output=True,
            text=True,
            check=True,
        )
        data = json.loads(cli_res.stdout)
        self.assertIn(data["status"], ("pass", "incomplete"))
        self.assertTrue(data["input_completeness"]["is_complete"])
        self.assertEqual(data["runs"]["total_runs"], 1)

    def test_long_mode_continues_until_duration_after_runs_limit(self) -> None:
        """В режиме --long досрочное завершение числа запусков не останавливает наблюдение."""
        mock_report = {"run_id": "long-run-1", "status": "succeeded"}
        db_store = {"long-run-1": {"run_id": "long-run-1", "status": "succeeded"}}

        rss_values = [150.0, 151.0, 152.0, 153.0, 154.0, 155.0]

        def mock_rss(_pid: int) -> float:
            return rss_values.pop(0) if rss_values else 156.0

        usb_polls = [True, True, False, True, True]

        def mock_usb(_s: str) -> bool:
            return usb_polls.pop(0) if usb_polls else True

        shutdown_entered = threading.Event()

        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=8888,
                is_long=True,
                runs_limit=1,
                max_duration_sec=0.25,
                sample_interval=0.03,
                poll_interval=0.01,
                desktop_shutdown_timeout=0.5,
                run_diagnostics_fn=lambda *a, **kw: mock_report,
                get_run_fn=lambda _p, rid: db_store.get(rid),
                check_usb_fn=mock_usb,
                get_rss_fn=mock_rss,
                # Desktop остаётся живым весь основной цикл и закрывается в фазе ожидания выхода
                is_alive_fn=lambda _p: not shutdown_entered.is_set(),
                get_exit_code_fn=lambda _p: 0 if shutdown_entered.is_set() else None,
                get_children_fn=lambda _p: 0,
            )
            orig_wait = recorder._wait_for_desktop_shutdown

            def mark_shutdown_wait():
                shutdown_entered.set()
                return orig_wait()

            recorder._wait_for_desktop_shutdown = mark_shutdown_wait
            summary = recorder.run()

        self.assertEqual(summary["runs_recorded"], 1)
        self.assertGreaterEqual(
            summary["duration_sec"],
            0.20,
            "Наблюдение должно продолжаться до конца установленного max_duration_sec",
        )
        self.assertGreaterEqual(
            summary["samples_recorded"],
            3,
            "Замеры RSS должны продолжаться после достижения лимита запусков",
        )
        self.assertTrue(summary["has_shutdown"])

        # Проверяем сквозной разбор soak_report
        soak_rep = parse_soak_file(self.output_jsonl, warmup_sec=0.0)
        self.assertEqual(soak_rep.runs.total_runs, 1)
        self.assertGreaterEqual(soak_rep.rss.post_warmup_samples_count, 3)
        self.assertEqual(soak_rep.cycles.full_cycles, 1)
        self.assertTrue(soak_rep.input_completeness.is_complete)

    def test_adb_glitch_does_not_emit_false_transitions(self) -> None:
        """Сбой ADB (is_reliable=False) между успешными опросами не порождает ложных переходов."""
        # 1. Телефон был подключён, затем ADB дал сбой, затем снова ответил, что телефон подключён
        glitch_sequence = [
            UsbPollResult(is_reliable=True, is_connected=True),   # Исходный замер
            UsbPollResult(is_reliable=True, is_connected=True),   # Опрос 1: на связи
            UsbPollResult(is_reliable=False, is_connected=False),  # Опрос 2: сбой ADB!
            UsbPollResult(is_reliable=True, is_connected=True),   # Опрос 3: ADB восстановился
        ]

        def mock_usb_glitch(_s: str) -> UsbPollResult:
            if glitch_sequence:
                return glitch_sequence.pop(0)
            return UsbPollResult(is_reliable=True, is_connected=True)

        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=9999,
                runs_limit=1,
                max_duration_sec=5.0,
                run_diagnostics_fn=lambda *a, **kw: {"run_id": "r1", "status": "succeeded"},
                get_run_fn=lambda _p, rid: {"run_id": rid, "status": "succeeded"},
                check_usb_fn=mock_usb_glitch,
                get_rss_fn=lambda _p: 150.0,
                is_alive_fn=lambda _p: True,
                get_children_fn=lambda _p: 0,
            )
            recorder.run()

        records = [json.loads(line) for line in self.output_jsonl.read_text(encoding="utf-8").strip().splitlines()]
        transitions = [r["type"] for r in records if r["type"] in ("disconnect", "reconnect")]
        self.assertEqual(
            transitions,
            [],
            "Сбой опроса ADB не должен приводить к ложным записям disconnect или reconnect",
        )

        # 2. Телефон физически отключился во время сбоя ADB: переход через пропуск наблюдения не засчитывается
        output_gap = Path(self.tmp_dir.name) / "output_gap.jsonl"
        db_gap = Path(self.tmp_dir.name) / "test_gap.sqlite3"
        gap_sequence = [
            UsbPollResult(is_reliable=True, is_connected=True),   # Исходный
            UsbPollResult(is_reliable=False, is_connected=False),  # Сбой ADB!
            UsbPollResult(is_reliable=True, is_connected=False),  # Восстановление, телефон отключён во время сбоя
        ]
        with open(output_gap, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=db_gap,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=9999,
                runs_limit=1,
                max_duration_sec=5.0,
                run_diagnostics_fn=lambda *a, **kw: {"run_id": "r2", "status": "succeeded"},
                get_run_fn=lambda _p, rid: {"run_id": rid, "status": "succeeded"},
                check_usb_fn=lambda _s: gap_sequence.pop(0) if gap_sequence else UsbPollResult(is_reliable=True, is_connected=False),
                get_rss_fn=lambda _p: 150.0,
                is_alive_fn=lambda _p: True,
                get_children_fn=lambda _p: 0,
            )
            recorder.run()

        gap_records = [json.loads(line) for line in output_gap.read_text(encoding="utf-8").strip().splitlines()]
        gap_transitions = [r["type"] for r in gap_records if r["type"] in ("disconnect", "reconnect")]
        self.assertEqual(
            gap_transitions,
            [],
            "Переход через пропуск наблюдения при сбое ADB не должен регистрироваться как событие",
        )

    def test_macos_proc_listchildpids_exact_count(self) -> None:
        """На macOS proc_listchildpids возвращает точное число (1, а не 0) для живого дочернего процесса."""
        import subprocess
        import sys

        if sys.platform == "darwin":
            proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(5)"])
            try:
                count = get_remaining_children_count(os.getpid())
                self.assertIsNotNone(count)
                self.assertGreaterEqual(count, 1, f"Ожидался минимум 1 процесс, получено {count}")
            finally:
                proc.kill()
                proc.wait()

        # Проверка логики парсинга (устранение ошибки деления на 4)
        class MockLibc:
            def proc_listchildpids(self, pid, buf, bufsiz):
                buf[0] = 54321
                return 1  # 1 процесс

        with mock.patch("scripts.record_desktop_pilot.sys.platform", "darwin"), mock.patch(
            "ctypes.CDLL", return_value=MockLibc()
        ):
            count = get_remaining_children_count(1234)
            self.assertEqual(count, 1, "При возврате 1 функция должна возвращать 1, а не 0")

    def test_unavailable_final_metric_saves_incomplete_journal_without_artificial_shutdown(self) -> None:
        """При недоступности итоговой метрики или неопределённости запись shutdown не пишется, журнал остаётся неполным."""
        mock_report = {"run_id": "r-unavail", "status": "succeeded"}
        db_store = {"r-unavail": {"run_id": "r-unavail", "status": "succeeded"}}

        # Случай А: Итоговая метрика детей недоступна (None)
        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=9999,
                runs_limit=1,
                max_duration_sec=5.0,
                run_diagnostics_fn=lambda *a, **kw: mock_report,
                get_run_fn=lambda _p, rid: db_store.get(rid),
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 150.0,
                is_alive_fn=lambda _p: True,
                get_children_fn=lambda _p: None,  # Недоступная метрика!
            )
            summary = recorder.run()

        self.assertFalse(summary["has_shutdown"])
        self.assertIsNone(summary["remaining_children"])

        # Проверка отчётчиком: журнал неполный (incomplete), shutdown отсутствует
        soak_rep = parse_soak_file(self.output_jsonl, warmup_sec=0.0)
        self.assertFalse(soak_rep.input_completeness.has_shutdown)
        self.assertFalse(soak_rep.input_completeness.is_complete)
        self.assertEqual(soak_rep.status, "incomplete")

        # Случай Б: Нетерминальный статус (running/queued) в SQLite оставляет журнал неполным
        output_nonterminal = Path(self.tmp_dir.name) / "output_nonterminal.jsonl"
        db_nonterminal = Path(self.tmp_dir.name) / "test_nonterminal.sqlite3"
        with open(output_nonterminal, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=db_nonterminal,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=9999,
                runs_limit=1,
                max_duration_sec=0.05,
                poll_interval=0.01,
                run_diagnostics_fn=lambda *a, **kw: {"run_id": "r-run", "status": "running"},
                get_run_fn=lambda _p, rid: {"run_id": rid, "status": "running"},  # Нетерминальный статус!
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 150.0,
                is_alive_fn=lambda _p: True,
                get_children_fn=lambda _p: 0,
            )
            summary_nt = recorder.run()

        self.assertEqual(
            summary_nt["runs_recorded"],
            0,
            "Нетерминальный статус не должен увеличивать счётчик выполненных запусков",
        )
        self.assertFalse(summary_nt["has_shutdown"], "Неопределённость должна исключать запись shutdown")
        soak_rep_nt = parse_soak_file(output_nonterminal, warmup_sec=0.0)
        self.assertFalse(soak_rep_nt.input_completeness.is_complete)
        self.assertEqual(soak_rep_nt.status, "incomplete")

    def test_validation_rejects_existing_db_prod_journal_jsonl_and_locks(self) -> None:
        """Отказ от существующей базы, штатного журнала (script-runs.sqlite3), совпадения с jsonl и lock-файлов."""
        # 1. Существующий файл базы данных
        existing_db = Path(self.tmp_dir.name) / "already_exists.sqlite3"
        existing_db.write_text("dummy", encoding="utf-8")
        with self.assertRaises(ValueError) as ctx:
            validate_database_path(existing_db, self.output_jsonl)
        self.assertIn("уже существует", str(ctx.exception))

        # 2. Штатный журнал запусков script-runs.sqlite3
        prod_db = Path(self.tmp_dir.name) / "script-runs.sqlite3"
        with self.assertRaises(ValueError) as ctx:
            validate_database_path(prod_db, self.output_jsonl)
        self.assertIn("штатный журнал", str(ctx.exception))

        # 3. Совпадение пути БД с выходным файлом JSONL
        with self.assertRaises(ValueError) as ctx:
            validate_database_path(self.output_jsonl, self.output_jsonl)
        self.assertIn("совпадает с выходным JSONL", str(ctx.exception))

        # 4. Недопустимое расширение .lock
        lock_db = Path(self.tmp_dir.name) / "dangerous.lock"
        with self.assertRaises(ValueError) as ctx:
            validate_database_path(lock_db, self.output_jsonl)
        self.assertIn("Недопустимое расширение", str(ctx.exception))

        # 5. Служебные расширения (.wal, .shm, .log)
        for bad_ext in (".wal", ".shm", ".log"):
            bad_path = Path(self.tmp_dir.name) / f"corrupt{bad_ext}"
            with self.assertRaises(ValueError) as ctx:
                validate_database_path(bad_path, self.output_jsonl)
            self.assertIn("Недопустимое расширение", str(ctx.exception))

        # 6. Конфликтующий companion-файл .lock или -wal
        companion_target = Path(self.tmp_dir.name) / "locked_run.sqlite3"
        companion_lock = Path(self.tmp_dir.name) / "locked_run.sqlite3.lock"
        companion_lock.write_text("lock", encoding="utf-8")
        with self.assertRaises(ValueError) as ctx:
            validate_database_path(companion_target, self.output_jsonl)
        self.assertIn("конфликтующий служебный файл", str(ctx.exception))

    def test_long_mode_alive_desktop_leaves_journal_incomplete(self) -> None:
        """В режиме --long живой Desktop при финализации оставляет журнал неполным (без искусственного shutdown)."""
        mock_report = {"run_id": "r-alive", "status": "succeeded"}
        db_store = {"r-alive": {"run_id": "r-alive", "status": "succeeded"}}

        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=77777,
                is_long=True,
                runs_limit=1,
                max_duration_sec=0.1,
                sample_interval=0.02,
                poll_interval=0.01,
                desktop_shutdown_timeout=0.05,
                run_diagnostics_fn=lambda *a, **kw: mock_report,
                get_run_fn=lambda _p, rid: db_store.get(rid),
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 150.0,
                is_alive_fn=lambda _p: True,  # Desktop остаётся ЖИВЫМ!
                get_children_fn=lambda _p: 0,
            )
            summary = recorder.run()

        self.assertFalse(summary["has_shutdown"], "При живом Desktop shutdown не должен записываться")
        self.assertIsNone(summary["remaining_children"])

        # Проверяем soak_report
        soak_rep = parse_soak_file(self.output_jsonl, warmup_sec=0.0)
        self.assertFalse(soak_rep.input_completeness.has_shutdown)
        self.assertFalse(soak_rep.input_completeness.is_complete)
        self.assertEqual(soak_rep.status, "incomplete")

    def test_desktop_pid_reused_with_changed_start_time_detected_as_crash(self) -> None:
        """Переиспользование PID Desktop с изменившимся временем старта фиксируется как crash."""
        start_times = [100.0, 100.0, 200.0]

        def mock_start_time(_pid: int) -> float | None:
            return start_times.pop(0) if start_times else 200.0

        with mock.patch("scripts.record_desktop_pilot.get_process_start_time", side_effect=mock_start_time):
            with open(self.output_jsonl, "x", encoding="utf-8") as f:
                recorder = PilotRecorder(
                    f,
                    db_path=self.db_path,
                    devices=self.target_serials,
                    track_device="DEVICE_SERIAL_A",
                    desktop_pid=55555,
                    runs_limit=1,
                    max_duration_sec=0.2,
                    poll_interval=0.01,
                    run_diagnostics_fn=lambda *a, **kw: {"run_id": "r1", "status": "succeeded"},
                    get_run_fn=lambda _p, rid: {"run_id": rid, "status": "succeeded"},
                    check_usb_fn=lambda _s: True,
                    get_rss_fn=lambda _p: 160.0,
                    is_alive_fn=lambda _p: True,
                    get_children_fn=lambda _p: 0,
                )
                summary = recorder.run()

        self.assertGreaterEqual(summary["crashes"], 1, "Смена времени старта PID должна учитываться как crash")

    def test_adb_daemon_restart_in_stderr_treated_as_unreliable(self) -> None:
        """Перезапуск демона ADB в stderr/stdout считается недостоверным опросом даже при коде 0."""
        # 1. Проверяем напрямую check_usb_device_state
        mock_completed_restart = subprocess.CompletedProcess(
            args=["adb", "devices", "-l"],
            returncode=0,
            stdout="List of devices attached\nDEV_1 device usb:1-1 transport_id:1\n",
            stderr="* daemon not running; starting now at tcp:5037\n* daemon started successfully\n",
        )
        with mock.patch("subprocess.run", return_value=mock_completed_restart):
            poll_res = check_usb_device_state("DEV_1", adb_path="adb")
            self.assertFalse(poll_res.is_reliable, "Перезапуск демона должен делать опрос недостоверным")
            self.assertFalse(poll_res.is_connected)

        # 2. Проверяем в PilotRecorder: такой сбой не порождает ложных переходов
        glitch_polls = [
            UsbPollResult(is_reliable=True, is_connected=True),
            UsbPollResult(is_reliable=False, is_connected=False),  # Перезапуск демона!
            UsbPollResult(is_reliable=True, is_connected=True),
        ]
        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=9999,
                runs_limit=1,
                max_duration_sec=1.0,
                poll_interval=0.01,
                run_diagnostics_fn=lambda *a, **kw: {"run_id": "r-adb", "status": "succeeded"},
                get_run_fn=lambda _p, rid: {"run_id": rid, "status": "succeeded"},
                check_usb_fn=lambda _s: glitch_polls.pop(0) if glitch_polls else UsbPollResult(True, True),
                get_rss_fn=lambda _p: 150.0,
                is_alive_fn=lambda _p: True,
                get_children_fn=lambda _p: 0,
            )
            recorder.run()

        records = [json.loads(line) for line in self.output_jsonl.read_text(encoding="utf-8").strip().splitlines()]
        transitions = [r["type"] for r in records if r["type"] in ("disconnect", "reconnect")]
        self.assertEqual(transitions, [], "Перезапуск ADB не должен вызывать ложных переходов")

    def test_path_conflicts_for_jsonl_and_database(self) -> None:
        """Проверка конфликтов JSONL с файлами -wal, -shm, -journal, .lock и эксклюзивного резервирования базы."""
        # 1. Конфликты выходного JSONL с сопутствующими файлами
        for suffix in ("-wal", "-shm", "-journal", ".lock"):
            conflict_file = Path(self.tmp_dir.name) / f"pilot.jsonl{suffix}"
            conflict_file.write_text("conflict", encoding="utf-8")
            target_out = Path(self.tmp_dir.name) / "pilot.jsonl"
            with self.assertRaises(ValueError) as ctx:
                validate_output_path(target_out, self.db_path)
            self.assertIn("конфликтующий служебный файл", str(ctx.exception))
            conflict_file.unlink()

        # 2. Эксклюзивное резервирование базы SQLite
        fresh_db = Path(self.tmp_dir.name) / "fresh_reserved.sqlite3"
        reserved_path = reserve_sqlite_database(fresh_db)
        self.assertTrue(reserved_path.exists())

        # Повторное резервирование той же базы падает с FileExistsError
        with self.assertRaises(FileExistsError):
            reserve_sqlite_database(fresh_db)

    def test_diagnostic_at_deadline_processed_exactly_once(self) -> None:
        """На дедлайне запущенная диагностика обрабатывается ровно один раз, а при невозможности подтвердить журнал остаётся неполным."""
        # Случай А: Диагностика завершается на границе дедлайна и подтверждается в SQLite
        mock_report = {"run_id": "r-deadline", "status": "succeeded"}
        db_store = {"r-deadline": {"run_id": "r-deadline", "status": "succeeded"}}

        def diag_crossing_deadline(*_a, **_kw):
            # Детерминированно переводим часы начала назад, чтобы дедлайн наступил во время диагностики
            recorder.start_mono -= 10.0
            return mock_report

        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=12345,
                runs_limit=1,
                max_duration_sec=5.0,
                poll_interval=0.005,
                run_diagnostics_fn=diag_crossing_deadline,
                get_run_fn=lambda _p, rid: db_store.get(rid),
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 140.0,
                is_alive_fn=lambda _p: True,
                get_children_fn=lambda _p: 0,
            )
            summary = recorder.run()

        self.assertEqual(summary["runs_recorded"], 1, "Диагностика на дедлайне должна быть учтена ровно один раз")
        records = [json.loads(line) for line in self.output_jsonl.read_text(encoding="utf-8").strip().splitlines()]
        run_records = [r for r in records if r["type"] == "run"]
        self.assertEqual(len(run_records), 1, "Запись run должна появиться в JSONL ровно один раз")

        # Случай Б: Диагностика на дедлайне возвращает неподтверждаемый результат -> журнал неполный
        output_unconf = Path(self.tmp_dir.name) / "output_unconfirmed.jsonl"
        db_unconf = Path(self.tmp_dir.name) / "test_unconf.sqlite3"
        with open(output_unconf, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=db_unconf,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=12345,
                runs_limit=1,
                max_duration_sec=5.0,
                poll_interval=0.005,
                run_diagnostics_fn=diag_crossing_deadline,
                get_run_fn=lambda _p, _rid: None,  # SQLite не подтверждает запуск!
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 140.0,
                is_alive_fn=lambda _p: True,
                get_children_fn=lambda _p: 0,
            )
            summary_unconf = recorder.run()

        self.assertEqual(summary_unconf["runs_recorded"], 0)
        self.assertFalse(summary_unconf["has_shutdown"], "При неподтверждённом запуске shutdown не должен писаться")
        soak_rep_unconf = parse_soak_file(output_unconf, warmup_sec=0.0)
        self.assertFalse(soak_rep_unconf.input_completeness.is_complete)
        self.assertEqual(soak_rep_unconf.status, "incomplete")

    def test_clean_desktop_shutdown_on_real_subprocess(self) -> None:
        """Проверка штатного закрытия Desktop на реальном отдельном тестовом процессе (код выхода 0)."""
        # Запускаем реальный процесс Desktop с перехватом SIGTERM и сигналом готовности
        script = (
            "import signal, sys, time\n"
            "signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))\n"
            "sys.stdout.write('ready\\n')\n"
            "sys.stdout.flush()\n"
            "time.sleep(30)\n"
        )
        proc = self._start_ready_subprocess(script)

        with open(self.output_jsonl, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=self.db_path,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_proc=proc,
                is_long=True,
                runs_limit=1,
                max_duration_sec=0.05,
                poll_interval=0.01,
                desktop_shutdown_timeout=2.0,
                run_diagnostics_fn=lambda *a, **kw: {"run_id": "r-proc", "status": "succeeded"},
                get_run_fn=lambda _p, rid: {"run_id": rid, "status": "succeeded"},
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 155.0,
                get_children_fn=lambda _p: 0,
            )

            def terminate_cleanly() -> None:
                proc.terminate()
                proc.wait(timeout=5.0)

            summary = self._run_with_shutdown_action(recorder, terminate_cleanly)

        self.assertTrue(summary["has_shutdown"], "При штатном закрытии процесса должен записаться shutdown")
        self.assertEqual(summary["remaining_children"], 0)
        soak_rep = parse_soak_file(self.output_jsonl, warmup_sec=0.0)
        self.assertTrue(soak_rep.input_completeness.is_complete)
        self.assertEqual(soak_rep.shutdown.remaining_children, 0)
        self.assertEqual(soak_rep.shutdown.crashes, 0)

    def test_forced_kill_of_desktop_subprocess_detected_as_crash(self) -> None:
        """Принудительное завершение наблюдаемого процесса (kill -9) в окне ожидания фиксируется как crash."""
        out_kill = Path(self.tmp_dir.name) / "output_kill.jsonl"
        db_kill = Path(self.tmp_dir.name) / "test_kill.sqlite3"

        script = (
            "import sys, time\n"
            "sys.stdout.write('ready\\n')\n"
            "sys.stdout.flush()\n"
            "time.sleep(30)\n"
        )
        proc = self._start_ready_subprocess(script)

        with open(out_kill, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=db_kill,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_proc=proc,
                is_long=True,
                runs_limit=1,
                max_duration_sec=0.05,
                poll_interval=0.01,
                desktop_shutdown_timeout=2.0,
                run_diagnostics_fn=lambda *a, **kw: {"run_id": "r-kill", "status": "succeeded"},
                get_run_fn=lambda _p, rid: {"run_id": rid, "status": "succeeded"},
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 155.0,
                get_children_fn=lambda _p: 0,
            )

            def force_kill() -> None:
                proc.kill()  # Отправляет SIGKILL (код выхода -9)
                proc.wait(timeout=5.0)

            summary = self._run_with_shutdown_action(recorder, force_kill)

        self.assertEqual(summary["crashes"], 1, "Принудительный выход с кодом -9 должен учитываться как сбой")
        self.assertTrue(summary["has_shutdown"], "Для подтверждённого завершения (сбоя) должна создаваться запись shutdown")
        soak_rep = parse_soak_file(out_kill, warmup_sec=0.0)
        self.assertEqual(soak_rep.status, "fail", "Статус отчёта должен быть fail из-за зафиксированного сбоя")
        self.assertEqual(soak_rep.shutdown.crashes, 1)

    def test_managed_desktop_exit_before_deadline_counts_as_failure(self) -> None:
        """Раннее завершение управляемого процесса до дедлайна наблюдения фиксируется как сбой."""
        output = Path(self.tmp_dir.name) / "early_exit.jsonl"
        database = Path(self.tmp_dir.name) / "early_exit.sqlite3"
        script = (
            "import sys\n"
            "sys.stdout.write('ready\\n')\n"
            "sys.stdout.flush()\n"
            "sys.stdin.read(1)\n"
        )
        process = self._start_ready_subprocess(script)

        def trigger_early_exit(*_a, **_kw):
            # Закрываем stdin уже внутри основного цикла наблюдения, чтобы процесс вышел с кодом 0 до дедлайна
            if process.stdin is not None and not process.stdin.closed:
                process.stdin.close()
            process.wait(timeout=5.0)
            return {"run_id": "early", "status": "succeeded"}

        with output.open("x", encoding="utf-8") as handle:
            recorder = PilotRecorder(
                handle,
                db_path=database,
                devices=self.target_serials,
                track_device=self.target_serials[0],
                desktop_proc=process,
                is_long=True,
                runs_limit=1,
                max_duration_sec=0.4,
                poll_interval=0.01,
                desktop_shutdown_timeout=1.0,
                run_diagnostics_fn=trigger_early_exit,
                get_run_fn=lambda _path, run_id: {"run_id": run_id, "status": "succeeded"},
                check_usb_fn=lambda _serial: True,
                get_rss_fn=lambda _pid: 155.0,
                get_children_fn=lambda _pid: 0,
            )
            report = recorder.run()
        self.assertEqual(process.wait(timeout=2.0), 0)

        self.assertEqual(report["crashes"], 1)
        self.assertTrue(report["has_shutdown"])
        self.assertEqual(parse_soak_file(output, warmup_sec=0.0).status, "fail")

    def test_external_pid_disappearance_leaves_journal_incomplete(self) -> None:
        """Если для внешнего PID доступно только наблюдение его исчезновения, журнал остаётся неполным."""
        out_ext = Path(self.tmp_dir.name) / "output_ext.jsonl"
        db_ext = Path(self.tmp_dir.name) / "test_ext.sqlite3"

        shutdown_entered = threading.Event()
        with open(out_ext, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=db_ext,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_pid=99999,  # Внешний фиктивный PID (не дочерний процесс)
                is_long=True,
                runs_limit=1,
                max_duration_sec=0.05,
                poll_interval=0.01,
                desktop_shutdown_timeout=0.5,
                run_diagnostics_fn=lambda *a, **kw: {"run_id": "r-ext", "status": "succeeded"},
                get_run_fn=lambda _p, rid: {"run_id": rid, "status": "succeeded"},
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 155.0,
                # Внешний PID жив во время наблюдения и исчезает в окне ожидания выхода
                is_alive_fn=lambda _p: not shutdown_entered.is_set(),
                get_children_fn=lambda _p: 0,
            )
            orig_wait = recorder._wait_for_desktop_shutdown

            def mark_shutdown_wait():
                shutdown_entered.set()
                return orig_wait()

            recorder._wait_for_desktop_shutdown = mark_shutdown_wait
            summary = recorder.run()

        self.assertFalse(summary["has_shutdown"], "Для внешнего PID без подтверждения кода выхода shutdown не должен создаваться")
        soak_rep = parse_soak_file(out_ext, warmup_sec=0.0)
        self.assertEqual(soak_rep.status, "incomplete")
        self.assertFalse(soak_rep.input_completeness.is_complete)

    def test_unrelated_process_termination_does_not_affect_desktop(self) -> None:
        """Завершение стороннего процесса не подменяет закрытие наблюдаемого Desktop."""
        out_unrel = Path(self.tmp_dir.name) / "output_unrel.jsonl"
        db_unrel = Path(self.tmp_dir.name) / "test_unrel.sqlite3"

        script_desktop = (
            "import signal, sys, time\n"
            "signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))\n"
            "sys.stdout.write('ready\\n')\n"
            "sys.stdout.flush()\n"
            "time.sleep(30)\n"
        )
        script_other = (
            "import sys, time\n"
            "sys.stdout.write('ready\\n')\n"
            "sys.stdout.flush()\n"
            "time.sleep(30)\n"
        )
        desktop_proc = self._start_ready_subprocess(script_desktop)
        other_proc = self._start_ready_subprocess(script_other)

        def kill_other_during_observation(*_a, **_kw):
            # Убиваем сторонний процесс в фазе активного наблюдения за Desktop
            other_proc.kill()
            other_proc.wait(timeout=5.0)
            return {"run_id": "r-unrelated", "status": "succeeded"}

        with open(out_unrel, "x", encoding="utf-8") as f:
            recorder = PilotRecorder(
                f,
                db_path=db_unrel,
                devices=self.target_serials,
                track_device="DEVICE_SERIAL_A",
                desktop_proc=desktop_proc,
                is_long=True,
                runs_limit=1,
                max_duration_sec=0.05,
                poll_interval=0.01,
                desktop_shutdown_timeout=2.0,
                run_diagnostics_fn=kill_other_during_observation,
                get_run_fn=lambda _p, rid: {"run_id": rid, "status": "succeeded"},
                check_usb_fn=lambda _s: True,
                get_rss_fn=lambda _p: 155.0,
                get_children_fn=lambda _p: 0,
            )

            def terminate_desktop_cleanly() -> None:
                desktop_proc.terminate()
                desktop_proc.wait(timeout=5.0)

            summary = self._run_with_shutdown_action(recorder, terminate_desktop_cleanly)

        self.assertTrue(summary["has_shutdown"], "После закрытия целевого Desktop должен быть shutdown")
        self.assertEqual(summary["crashes"], 0, "Гибель стороннего процесса не должна учитываться как сбой Desktop")
        soak_rep = parse_soak_file(out_unrel, warmup_sec=0.0)
        self.assertEqual(soak_rep.shutdown.crashes, 0)

if __name__ == "__main__":
    unittest.main()
