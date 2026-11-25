#!/usr/bin/env python3
"""Стендовый воспроизводимый бенчмарк отзывчивости ParkView на синтетических данных.

Проводит замеры производительности интерфейса «Парк» (ParkView) на синтетических
снимках из 2, 5 и 10 устройств.

ВАЖНО:
- Это синтетический прогон БЕЗ видеопотоков, физических телефонов, кабелей, ADB и Hub.
- В длительность каждого замера включено: время вызова метода Python
  (set_devices / set_search_query / select_group / selection_set)
  и синхронная обработка очереди событий Tk и перерисовка геометрии (root.update()),
  измеряемые через time.perf_counter().
- Для сценария обрыва USB проверяется корректность:
  1) устройство остаётся в составе группы;
  2) статус устройства переходит в «Нет связи»;
  3) выбранная строка определяется по стабильному ID (device_id / serial).
- При отсутствии графической сессии выводится понятная причина.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys
import tempfile
import time
import tkinter as tk
from typing import Any, Sequence

# Добавляем корень проекта в sys.path для прямого запуска скрипта
_PROJECT_ROOT = Path(__file__).resolve().parent.parent
if str(_PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(_PROJECT_ROOT))

from desktop import theme
from desktop.device_groups import DeviceGroupStore
from desktop.park_view import ParkView


DEFAULT_COUNTS: tuple[int, ...] = (2, 5, 10)
DEFAULT_REPEATS: int = 30
DEFAULT_WARMUP: int = 5
QUICK_REPEATS: int = 5
QUICK_WARMUP: int = 1

# Модели для синтетических снимков
SYNTHETIC_MODELS = (
    "Pixel 7",
    "Redmi Note 11",
    "Realme C30s",
    "Samsung Galaxy A53",
    "Xiaomi 13",
    "Motorola Edge 40",
)


def can_initialize_tk() -> tuple[bool, str]:
    """Проверяет возможность создания графической сессии Tkinter."""
    try:
        root = tk.Tk()
        root.withdraw()
        patchlevel = str(root.tk.call("info", "patchlevel"))
        root.destroy()
        return True, f"Tk {patchlevel}"
    except Exception as exc:
        return False, str(exc)


def generate_synthetic_devices(count: int, *, step_offset: int = 0) -> list[dict[str, Any]]:
    """Генерирует воспроизводимый список синтетических устройств."""
    devices: list[dict[str, Any]] = []
    for i in range(count):
        idx = i + 1
        dev_id = f"SYNTH_DEV_{idx:03d}"
        model = SYNTHETIC_MODELS[i % len(SYNTHETIC_MODELS)]
        name = f"Phone-{idx:02d}"
        battery = ((50 + (idx * 9) + step_offset) % 95) + 5
        devices.append({
            "device_id": dev_id,
            "name": name,
            "model": model,
            "status": "Готов · USB",
            "battery": battery,
            "last_seen": f"10:{idx:02d}:{(step_offset % 60):02d}",
        })
    return devices


def calculate_percentile(sorted_samples: Sequence[float], p: float) -> float:
    """Вычисляет процентиль методом линейной интерполяции."""
    if not sorted_samples:
        return 0.0
    if len(sorted_samples) == 1:
        return sorted_samples[0]
    rank = (p / 100.0) * (len(sorted_samples) - 1)
    low_idx = int(rank)
    high_idx = min(low_idx + 1, len(sorted_samples) - 1)
    weight = rank - low_idx
    return sorted_samples[low_idx] * (1.0 - weight) + sorted_samples[high_idx] * weight


def calculate_stats(samples: Sequence[float]) -> dict[str, float | int]:
    """Вычисляет статистику по выборке измерений в миллисекундах."""
    if not samples:
        return {
            "count": 0,
            "p50": 0.0,
            "p95": 0.0,
            "max": 0.0,
            "min": 0.0,
            "mean": 0.0,
        }
    sorted_s = sorted(samples)
    return {
        "count": len(samples),
        "p50": round(calculate_percentile(sorted_s, 50.0), 3),
        "p95": round(calculate_percentile(sorted_s, 95.0), 3),
        "max": round(max(sorted_s), 3),
        "min": round(min(sorted_s), 3),
        "mean": round(sum(sorted_s) / len(sorted_s), 3),
    }


class ParkBenchmarkRunner:
    """Стендовый исполнитель замеров отзывчивости ParkView."""

    def __init__(
        self,
        root: tk.Tk,
        *,
        repeats: int = DEFAULT_REPEATS,
        warmup: int = DEFAULT_WARMUP,
    ) -> None:
        self.root = root
        self.repeats = max(1, repeats)
        self.warmup = max(0, warmup)
        self._tmp_dir = tempfile.TemporaryDirectory()
        self.store = DeviceGroupStore(Path(self._tmp_dir.name) / "benchmark-groups.json")
        self.park = ParkView(self.root, group_store=self.store)
        self.park.pack(fill=tk.BOTH, expand=True)
        self.root.update()

    def cleanup(self) -> None:
        """Очищает временные ресурсы."""
        try:
            self.park.destroy()
        except Exception:
            pass
        self._tmp_dir.cleanup()

    def run_for_count(self, device_count: int) -> dict[str, Any]:
        """Запускает полный цикл замеров для заданного количества телефонов."""
        base_devices = generate_synthetic_devices(device_count)

        # Подготовка группы для замера выбора группы и обрыва
        group_name = f"Группа-{device_count}"
        member_ids = [d["device_id"] for d in base_devices[::2]]
        self.store.create(group_name, member_ids)
        self.park.reload_groups()
        self.park.select_group(None)
        self.park.set_search_query("")
        self.park.set_devices(base_devices)
        self.root.update()

        results: dict[str, Any] = {
            "device_count": device_count,
            "operations": {},
            "correctness": {},
        }

        # 1. Отрисовка обновления (Render / refresh update)
        results["operations"]["render_update"] = self._measure_render_update(base_devices)

        # 2. Поиск по строке (Search query filtering)
        results["operations"]["search_filter"] = self._measure_search_filter(base_devices)

        # 3. Выбор строки в таблице (Row selection)
        results["operations"]["select_row"] = self._measure_row_selection(base_devices)

        # 4. Выбор группы (Group selection)
        results["operations"]["select_group"] = self._measure_group_selection(group_name)

        # 5. Имитация обрыва USB (Disconnect simulation + correctness)
        disconnect_res, correctness = self._measure_usb_disconnect(base_devices, group_name)
        results["operations"]["usb_disconnect"] = disconnect_res
        results["correctness"] = correctness

        return results

    def _measure_render_update(self, base_devices: list[dict[str, Any]]) -> dict[str, float | int]:
        """Замеряет время применения обновлённого снимка устройств и его отрисовки."""
        # Прогрев
        for w in range(self.warmup):
            updated = generate_synthetic_devices(len(base_devices), step_offset=w + 1)
            self.park.set_devices(updated)
            self.root.update()

        samples: list[float] = []
        for i in range(self.repeats):
            updated = generate_synthetic_devices(len(base_devices), step_offset=i + 10)
            t0 = time.perf_counter()
            self.park.set_devices(updated)
            self.root.update()
            t1 = time.perf_counter()
            samples.append((t1 - t0) * 1000.0)

        return calculate_stats(samples)

    def _measure_search_filter(self, base_devices: list[dict[str, Any]]) -> dict[str, float | int]:
        """Замеряет время поиска/фильтрации и обновления видимых строк."""
        self.park.set_devices(base_devices)
        self.root.update()
        search_target = base_devices[0]["name"]

        # Прогрев
        for w in range(self.warmup):
            q = search_target if (w % 2 == 0) else ""
            self.park.set_search_query(q)
            self.root.update()

        samples: list[float] = []
        for i in range(self.repeats):
            q = search_target if (i % 2 == 0) else ""
            t0 = time.perf_counter()
            self.park.set_search_query(q)
            self.root.update()
            t1 = time.perf_counter()
            samples.append((t1 - t0) * 1000.0)

        self.park.set_search_query("")
        self.root.update()
        return calculate_stats(samples)

    def _measure_row_selection(self, base_devices: list[dict[str, Any]]) -> dict[str, float | int]:
        """Замеряет время смены выбранной строки в таблице."""
        self.park.set_devices(base_devices)
        self.root.update()
        ids = [d["device_id"] for d in base_devices]

        # Прогрев
        for w in range(self.warmup):
            target = ids[w % len(ids)]
            self.park.tree.selection_set(target)
            self.park.tree.focus(target)
            self.root.update()

        samples: list[float] = []
        for i in range(self.repeats):
            target = ids[i % len(ids)]
            t0 = time.perf_counter()
            self.park.tree.selection_set(target)
            self.park.tree.focus(target)
            self.root.update()
            t1 = time.perf_counter()
            samples.append((t1 - t0) * 1000.0)

        return calculate_stats(samples)

    def _measure_group_selection(self, group_name: str) -> dict[str, float | int]:
        """Замеряет время переключения активной группы в комбобоксе."""
        # Прогрев
        for w in range(self.warmup):
            target_group = group_name if (w % 2 == 0) else None
            self.park.select_group(target_group)
            self.root.update()

        samples: list[float] = []
        for i in range(self.repeats):
            target_group = group_name if (i % 2 == 0) else None
            t0 = time.perf_counter()
            self.park.select_group(target_group)
            self.root.update()
            t1 = time.perf_counter()
            samples.append((t1 - t0) * 1000.0)

        self.park.select_group(None)
        self.root.update()
        return calculate_stats(samples)

    def _measure_usb_disconnect(
        self,
        base_devices: list[dict[str, Any]],
        group_name: str,
    ) -> tuple[dict[str, float | int], dict[str, bool]]:
        """Замеряет время реакции на обрыв USB и проверяет корректность сохранения состояния."""
        self.park.set_devices(base_devices)
        self.park.select_group(group_name)
        self.root.update()

        target_dev = base_devices[0]
        target_id = target_dev["device_id"]
        without_target = [d for d in base_devices if d["device_id"] != target_id]

        # Выбираем целевое устройство до обрыва
        self.park.select_device(target_id, True)
        self.park.tree.focus(target_id)
        self.park.tree.selection_set(target_id)
        self.root.update()

        # Прогрев
        for _ in range(self.warmup):
            self.park.set_devices(without_target)
            self.root.update()
            self.park.set_devices(base_devices)
            self.root.update()

        samples: list[float] = []
        correctness: dict[str, bool] = {
            "retained_in_devices": True,
            "status_is_no_connection": True,
            "retained_in_group_members": True,
            "selection_tracked_by_stable_id": True,
            "reconnect_restores_ready": True,
        }

        for _ in range(self.repeats):
            # 1. Измеряем обрыв (исключение из входящего снимка)
            t0 = time.perf_counter()
            self.park.set_devices(without_target)
            self.root.update()
            t1 = time.perf_counter()
            samples.append((t1 - t0) * 1000.0)

            # Проверка корректности состояния при обрыве
            dev_row = self.park.get_device(target_id)
            retained_in_devs = dev_row is not None
            status_no_conn = (dev_row.status == "Нет связи") if dev_row else False
            groups = self.park.get_groups()
            retained_in_group = target_id in groups.get(group_name, ())
            selection_stable = (
                target_id in self.park.selected_device_ids()
                and self.park.tree.selection() == (target_id,)
            )

            # Восстанавливаем подключение для следующей итерации
            self.park.set_devices(base_devices)
            self.root.update()
            reconnected_row = self.park.get_device(target_id)
            reconnect_ok = (reconnected_row.status == "Готов · USB") if reconnected_row else False

            correctness["retained_in_devices"] &= retained_in_devs
            correctness["status_is_no_connection"] &= status_no_conn
            correctness["retained_in_group_members"] &= retained_in_group
            correctness["selection_tracked_by_stable_id"] &= selection_stable
            correctness["reconnect_restores_ready"] &= reconnect_ok

        self.park.select_group(None)
        self.root.update()
        return calculate_stats(samples), correctness


def run_benchmark_suite(
    *,
    counts: Sequence[int] = DEFAULT_COUNTS,
    repeats: int = DEFAULT_REPEATS,
    warmup: int = DEFAULT_WARMUP,
) -> dict[str, Any]:
    """Запускает полный стендовый набор измерений и формирует итоговый отчёт."""
    try:
        root = tk.Tk()
    except tk.TclError as exc:
        raise RuntimeError(
            f"Графическая сессия Tkinter недоступна: {exc}.\n"
            "Запустите бенчмарк в сессии с доступным оконным сервером macOS / $DISPLAY."
        ) from exc
    results_by_count: list[dict[str, Any]] = []

    try:
        root.title("DroidHub · Замер «Парка»")
        root.geometry("940x540")
        theme.install(root)
        tk_info = f"Tk {root.tk.call('info', 'patchlevel')}"
        for count in counts:
            runner = ParkBenchmarkRunner(root, repeats=repeats, warmup=warmup)
            try:
                results_by_count.append(runner.run_for_count(count))
            finally:
                runner.cleanup()
    finally:
        root.destroy()

    return {
        "timestamp": time.strftime("%Y-%m-%d %H:%M:%S"),
        "environment": {
            "python_version": sys.version.split()[0],
            "platform": sys.platform,
            "tk_version": tk_info,
        },
        "benchmark_profile": {
            "synthetic": True,
            "video_active": False,
            "visible_window": True,
            "repeats": repeats,
            "warmup": warmup,
            "device_counts": list(counts),
            "timing_definition": (
                "Python method call (set_devices / set_search_query / select_group / selection_set) "
                "+ synchronous Tk event processing and layout recomputation (root.update()), "
                "measured via time.perf_counter()."
            ),
            "target_budget_ms": 150.0,
        },
        "results": results_by_count,
    }


OPERATION_TITLES = {
    "render_update": "Отрисовка обновления (set_devices)",
    "search_filter": "Поиск по подстроке имени",
    "select_row": "Выбор строки (selection_set)",
    "select_group": "Смена группы (select_group)",
    "usb_disconnect": "Обрыв USB (статус «Нет связи»)",
}


def format_text_report(report_data: dict[str, Any]) -> str:
    """Форматирует результаты бенчмарка в наглядный консольный отчёт."""
    env = report_data.get("environment", {})
    profile = report_data.get("benchmark_profile", {})
    lines: list[str] = [
        "=" * 82,
        " DroidHub Desktop: Стендовый замер отзывчивости ParkView (Синтетический стенд)",
        "=" * 82,
        f"Окружение: Python {env.get('python_version')} | {env.get('tk_version')} | Платформа: {env.get('platform')}",
        "Профиль:   СИНТЕТИЧЕСКИЙ ПРОГОН БЕЗ ВИДЕО. Физические телефоны, провода, ADB и Hub НЕ требуются.",
        f"Параметры: Повторов: {profile.get('repeats')}, Прогрев: {profile.get('warmup')}, Бюджет отклика (p95): ≤ {profile.get('target_budget_ms')} мс",
        "Методика:  В замер включены время вызова метода Python и синхронная обработка",
        "           очереди событий Tk и перерисовки геометрии (root.update()).",
        "-" * 82,
        f"{'Телефоны':<10} {'Операция':<36} {'Повторы':<8} {'p50 (мс)':<10} {'p95 (мс)':<10} {'Макс (мс)':<10}",
        "-" * 82,
    ]

    all_under_budget = True

    for block in report_data.get("results", []):
        count = block.get("device_count", 0)
        ops = block.get("operations", {})
        for op_key, op_name in OPERATION_TITLES.items():
            st = ops.get(op_key, {})
            p95 = st.get("p95", 0.0)
            if p95 > profile.get("target_budget_ms", 150.0):
                all_under_budget = False
            lines.append(
                f"{count:<10} {op_name:<36} {st.get('count', 0):<8} "
                f"{st.get('p50', 0.0):<10.3f} {p95:<10.3f} {st.get('max', 0.0):<10.3f}"
            )
        lines.append("-" * 82)

    lines.append("Проверка корректности при обрыве USB:")
    for block in report_data.get("results", []):
        count = block.get("device_count", 0)
        corr = block.get("correctness", {})
        c_dev = "✓" if corr.get("retained_in_devices") else "✗"
        c_status = "✓" if corr.get("status_is_no_connection") else "✗"
        c_group = "✓" if corr.get("retained_in_group_members") else "✗"
        c_sel = "✓" if corr.get("selection_tracked_by_stable_id") else "✗"
        c_rec = "✓" if corr.get("reconnect_restores_ready") else "✗"
        lines.append(
            f"  [Парк {count:02d}]: В списке={c_dev} | Статус «Нет связи»={c_status} | "
            f"В группе={c_group} | Выбор сохранён={c_sel} | Восстановление={c_rec}"
        )

    lines.append("-" * 82)
    budget_status = (
        "УСПЕХ: Все операции укладываются в норматив отклика p95 ≤ 150 мс."
        if all_under_budget
        else "ВНИМАНИЕ: Зафиксированы превышения норматива p95 > 150 мс."
    )
    lines.append(budget_status)
    lines.append("=" * 82)
    return "\n".join(lines)


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    """Разбирает аргументы командной строки."""
    parser = argparse.ArgumentParser(
        description="Стендовый замер отзывчивости ParkView на синтетических данных (без видео, ADB и Hub)."
    )
    parser.add_argument(
        "--counts",
        type=str,
        default="2,5,10",
        help="Список размеров парка через запятую (по умолчанию: 2,5,10)",
    )
    parser.add_argument(
        "--repeats",
        type=int,
        default=DEFAULT_REPEATS,
        help=f"Количество повторов замера на операцию (по умолчанию: {DEFAULT_REPEATS})",
    )
    parser.add_argument(
        "--warmup",
        type=int,
        default=DEFAULT_WARMUP,
        help=f"Количество итераций прогрева (по умолчанию: {DEFAULT_WARMUP})",
    )
    parser.add_argument(
        "--quick",
        action="store_true",
        help=f"Быстрый режим проверки (repeats={QUICK_REPEATS}, warmup={QUICK_WARMUP})",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="json_output",
        help="Вывести результаты в формате JSON",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=None,
        help="Сохранить итоговый JSON-отчёт в указанный файл",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    """Точка входа CLI бенчмарка."""
    args = parse_args(argv)

    # Разбор размеров парка
    try:
        counts = [int(c.strip()) for c in args.counts.split(",") if c.strip()]
        if not counts or any(count < 1 for count in counts):
            raise ValueError("Укажите один или несколько положительных размеров парка.")
    except Exception as exc:
        print(f"Ошибка в параметре --counts: {exc}", file=sys.stderr)
        return 2

    repeats = QUICK_REPEATS if args.quick else args.repeats
    warmup = QUICK_WARMUP if args.quick else args.warmup

    if not args.quick and repeats < DEFAULT_REPEATS:
        print(
            f"Предупреждение: для достоверного замера рекомендуется не менее {DEFAULT_REPEATS} повторов.",
            file=sys.stderr,
        )

    try:
        report_data = run_benchmark_suite(
            counts=counts,
            repeats=repeats,
            warmup=warmup,
        )
    except Exception as exc:
        print(f"Ошибка при выполнении бенчмарка: {exc}", file=sys.stderr)
        return 1

    if args.output:
        try:
            args.output.parent.mkdir(parents=True, exist_ok=True)
            args.output.write_text(json.dumps(report_data, indent=2, ensure_ascii=False), encoding="utf-8")
        except Exception as exc:
            print(f"Не удалось записать отчёт в {args.output}: {exc}", file=sys.stderr)
            return 1

    if args.json_output:
        print(json.dumps(report_data, indent=2, ensure_ascii=False))
    else:
        print(format_text_report(report_data))
        if args.output:
            print(f"JSON-отчёт сохранён в: {args.output}")

    return 0 if all(all(block["correctness"].values()) for block in report_data["results"]) else 1


if __name__ == "__main__":
    sys.exit(main())
