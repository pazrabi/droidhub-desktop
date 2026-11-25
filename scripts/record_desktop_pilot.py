#!/usr/bin/env python3
"""Регистратор USB-пилота DroidHub Desktop.

Запускает USB-диагностику через desktop.readiness_runtime, отслеживает USB-переходы
одного явно выбранного телефона, измеряет RSS процесса Desktop и формирует компактный
валидный JSONL-журнал для анализа через scripts/desktop_pilot_soak_report.py.

Формат JSONL (строго по контракту):
    {"elapsed_sec": 0.0, "type": "start"}
    {"elapsed_sec": 1.5, "type": "sample", "rss_mb": 150.2}
    {"elapsed_sec": 2.1, "type": "run", "status": "succeeded"}
    {"elapsed_sec": 3.0, "type": "disconnect"}
    {"elapsed_sec": 3.5, "type": "reconnect"}
    {"elapsed_sec": 4.0, "type": "shutdown", "crashes": 0, "lost_runs": 0, "remaining_children": 0}

Безопасность и приватность:
- Серийные номера телефонов, токены и сырой вывод ADB полностью исключены из выгрузки.
- Выходной файл создаётся строго эксклюзивно (без перезаписи, O_EXCL).
- База данных создаётся по строго новому изолированному пути и резервируется эксклюзивно
  до запуска диагностики.
- Проверяются конфликты JSONL и SQLite с сопутствующими файлами (-wal, -shm, -journal, .lock).
- Каждая запись сбрасывается на диск немедленно (flush + fsync).
- В режиме --long регистратор дожидается штатного закрытия Desktop оператором в пределах
  тайм-аута и проверяет отсутствие оставшихся дочерних процессов по PID и времени старта.
- Пока Desktop жив либо проверка недоступна/неопределённа, искусственный shutdown с нулями
  не пишется, журнал остаётся неполным.
"""

from __future__ import annotations

import argparse
from concurrent.futures import Future, ThreadPoolExecutor, TimeoutError
import ctypes
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time
from typing import Any, Callable, Sequence

# Добавляем корень проекта в sys.path
_PROJECT_ROOT = Path(__file__).resolve().parent.parent
if str(_PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(_PROJECT_ROOT))


ALLOWED_RUN_STATUSES = frozenset({"succeeded", "partial", "failed", "cancelled"})
NON_TERMINAL_RUN_STATUSES = frozenset({"queued", "running"})
FORBIDDEN_DB_SUFFIXES = frozenset({".lock", ".wal", ".shm", ".journal", ".log"})
COMPANION_CONFLICT_SUFFIXES = ("-wal", "-shm", "-journal", ".wal", ".shm", ".journal", ".lock", "-lock")


class FlattenAction(argparse.Action):
    """Позволяет передавать аргументы как повторением флага, так и списком."""

    def __call__(self, parser, namespace, values, option_string=None):
        items = list(getattr(namespace, self.dest, None) or [])
        if isinstance(values, list):
            items.extend(values)
        else:
            items.append(values)
        setattr(namespace, self.dest, items)


@dataclass(frozen=True)
class UsbPollResult:
    """Результат единичного опроса состояния USB-устройства."""

    is_reliable: bool
    is_connected: bool


# Структура ProcTaskInfo для чтения RSS через libproc на macOS (PROC_PIDTASKINFO = 4)
class ProcTaskInfo(ctypes.Structure):
    _fields_ = [
        ("pti_virtual_size", ctypes.c_uint64),
        ("pti_resident_size", ctypes.c_uint64),
        ("pti_total_user", ctypes.c_uint64),
        ("pti_total_system", ctypes.c_uint64),
        ("pti_threads_user", ctypes.c_uint64),
        ("pti_threads_system", ctypes.c_uint64),
        ("pti_policy", ctypes.c_int32),
        ("pti_faults", ctypes.c_int32),
        ("pti_pageins", ctypes.c_int32),
        ("pti_cow_faults", ctypes.c_int32),
        ("pti_messages_sent", ctypes.c_int32),
        ("pti_messages_received", ctypes.c_int32),
        ("pti_syscalls_mach", ctypes.c_int32),
        ("pti_syscalls_unix", ctypes.c_int32),
        ("pti_csw", ctypes.c_int32),
        ("pti_threadnum", ctypes.c_int32),
        ("pti_numrunning", ctypes.c_int32),
        ("pti_priority", ctypes.c_int32),
    ]


# Структура ProcBsdInfo для определения времени старта процесса на macOS (PROC_PIDTBSDINFO = 3)
class ProcBsdInfo(ctypes.Structure):
    _fields_ = [
        ("pbi_flags", ctypes.c_uint32),
        ("pbi_status", ctypes.c_uint32),
        ("pbi_xstatus", ctypes.c_uint32),
        ("pbi_pid", ctypes.c_uint32),
        ("pbi_ppid", ctypes.c_uint32),
        ("pbi_uid", ctypes.c_uint32),
        ("pbi_gid", ctypes.c_uint32),
        ("pbi_ruid", ctypes.c_uint32),
        ("pbi_rgid", ctypes.c_uint32),
        ("pbi_svuid", ctypes.c_uint32),
        ("pbi_svgid", ctypes.c_uint32),
        ("rfu_1", ctypes.c_uint32),
        ("pbi_comm", ctypes.c_char * 16),
        ("pbi_name", ctypes.c_char * 32),
        ("pbi_nfiles", ctypes.c_uint32),
        ("pbi_pgid", ctypes.c_uint32),
        ("pbi_pjobc", ctypes.c_uint32),
        ("pbi_e_tdev", ctypes.c_uint32),
        ("pbi_e_tpgid", ctypes.c_uint32),
        ("pbi_nice", ctypes.c_int32),
        ("pbi_start_tvsec", ctypes.c_uint64),
        ("pbi_start_tvusec", ctypes.c_uint64),
    ]


def get_process_rss_mb(pid: int) -> float | None:
    """Возвращает RSS процесса в мегабайтах (float > 0) или None при недоступности."""
    if pid <= 0:
        return None

    # 1. macOS: прямой системный вызов proc_pidinfo (PROC_PIDTASKINFO = 4) через libc
    if sys.platform == "darwin":
        try:
            libc = ctypes.CDLL(None)
            info = ProcTaskInfo()
            ret = libc.proc_pidinfo(pid, 4, 0, ctypes.byref(info), ctypes.sizeof(info))
            if ret == ctypes.sizeof(info) and info.pti_resident_size > 0:
                return round(info.pti_resident_size / (1024.0 * 1024.0), 2)
        except Exception:
            pass

    # 2. Linux: чтение /proc/<pid>/statm
    statm_path = Path(f"/proc/{pid}/statm")
    if statm_path.exists():
        try:
            parts = statm_path.read_text().split()
            if len(parts) >= 2:
                pages = int(parts[1])
                page_size = os.sysconf("SC_PAGE_SIZE")
                rss_mb = (pages * page_size) / (1024.0 * 1024.0)
                if rss_mb > 0:
                    return round(rss_mb, 2)
        except Exception:
            pass

    # 3. Для текущего процесса: resource.getrusage
    if pid == os.getpid():
        try:
            import resource

            maxrss = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
            if sys.platform == "darwin":
                rss_mb = maxrss / (1024.0 * 1024.0)
            else:
                rss_mb = maxrss / 1024.0
            if rss_mb > 0:
                return round(rss_mb, 2)
        except Exception:
            pass

    return None


def get_process_start_time(pid: int) -> float | None:
    """Возвращает время старта процесса для отслеживания переиспользования PID."""
    if pid <= 0:
        return None

    if sys.platform == "darwin":
        try:
            libc = ctypes.CDLL(None)
            info = ProcBsdInfo()
            ret = libc.proc_pidinfo(pid, 3, 0, ctypes.byref(info), ctypes.sizeof(info))
            if ret == ctypes.sizeof(info):
                return float(info.pbi_start_tvsec) + float(info.pbi_start_tvusec) / 1_000_000.0
        except Exception:
            pass

    stat_path = Path(f"/proc/{pid}/stat")
    if stat_path.exists():
        try:
            parts = stat_path.read_text().split(")")[-1].split()
            if len(parts) >= 20:
                return float(parts[19])
        except Exception:
            pass

    return None


def is_process_alive(pid: int) -> bool:
    """Проверяет существование и активность процесса по PID."""
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False


def get_process_children_pids(pid: int | None = None) -> list[int] | None:
    """Возвращает список PID дочерних процессов или None при ошибке/недоступности."""
    if pid is None or pid <= 0:
        return None

    if sys.platform == "darwin":
        try:
            libc = ctypes.CDLL(None)
            buf = (ctypes.c_int * 256)()
            # libc.proc_listchildpids возвращает точное количество дочерних PID (целое число >= 0)
            n = libc.proc_listchildpids(pid, buf, ctypes.sizeof(buf))
            if n >= 0:
                return [int(buf[i]) for i in range(n)]
            return None
        except Exception:
            return None

    # Linux: /proc/<pid>/task/<pid>/children
    task_children = Path(f"/proc/{pid}/task/{pid}/children")
    if task_children.exists():
        try:
            return [int(p) for p in task_children.read_text().split()]
        except Exception:
            pass

    return None


def get_remaining_children_count(pid: int | None = None) -> int | None:
    """Подсчитывает оставшиеся дочерние процессы или возвращает None при невозможности измерить."""
    if pid is None or pid <= 0:
        return None
    children = get_process_children_pids(pid)
    if children is None:
        return None
    return len(children)


def get_default_adb_path() -> str:
    """Находит актуальный путь к adb, согласованный с desktop.binaries.find_adb() и DroidHub.app."""
    env_path = os.environ.get("DROIDHUB_ADB_PATH")
    if env_path:
        expanded = os.path.expanduser(env_path)
        if os.path.isfile(expanded) and os.access(expanded, os.X_OK):
            return expanded

    app_bundle_adb = os.path.expanduser("~/Applications/DroidHub.app/Contents/Frameworks/tools/adb")
    if os.path.isfile(app_bundle_adb) and os.access(app_bundle_adb, os.X_OK):
        os.environ.setdefault("DROIDHUB_ADB_PATH", app_bundle_adb)
        return app_bundle_adb

    try:
        from desktop.binaries import find_adb

        info = find_adb()
        if info.found and info.path:
            return info.path
    except Exception:
        pass
    return "adb"


def check_usb_device_state(serial: str, adb_path: str | None = None) -> UsbPollResult:
    """Проверяет подключение телефона по физическому USB через adb devices -l.

    Возвращает UsbPollResult(is_reliable, is_connected).
    Проверяет физический USB по данным транспорта (наличие usb_info, положительный transport_id, не сеть, не эмулятор).
    Перезапуск демона в stderr или stdout считает недостоверным опросом даже при коде выхода 0.
    """
    from desktop.adb_client import is_network_serial, parse_adb_devices_output
    from desktop.process_flags import NO_CONSOLE

    if not serial or is_network_serial(serial) or serial.startswith("emulator-"):
        return UsbPollResult(is_reliable=True, is_connected=False)

    resolved_adb = adb_path or get_default_adb_path()
    try:
        res = subprocess.run(
            [resolved_adb, "devices", "-l"],
            capture_output=True,
            text=True,
            timeout=3.0,
            check=False,
            **NO_CONSOLE,
        )
        stderr = res.stderr or ""
        stdout = res.stdout or ""

        # Проверка на перезапуск демона (даже при returncode == 0)
        combined_err = f"{stderr} {stdout}".lower()
        daemon_restart_indicators = (
            "* daemon not running",
            "starting now at tcp",
            "* daemon started successfully",
            "cannot connect to daemon",
            "failed to check server version",
            "daemon still not running",
            "restarting in tcpip mode",
        )
        if any(ind in combined_err for ind in daemon_restart_indicators):
            return UsbPollResult(is_reliable=False, is_connected=False)

        if res.returncode != 0:
            return UsbPollResult(is_reliable=False, is_connected=False)

        devices = parse_adb_devices_output(stdout)
        matches = [d for d in devices if d.serial == serial]
        if not matches:
            return UsbPollResult(is_reliable=True, is_connected=False)

        if len(matches) != 1:
            return UsbPollResult(is_reliable=False, is_connected=False)

        dev = matches[0]

        # 1. Не сеть
        if dev.is_network or is_network_serial(dev.serial):
            return UsbPollResult(is_reliable=True, is_connected=False)
        # 2. Не эмулятор
        if dev.serial.startswith("emulator-"):
            return UsbPollResult(is_reliable=True, is_connected=False)
        # 3. Наличие признака USB по данным транспорта (usb_info)
        # Отсутствие признака USB само по себе недостаточно для подтверждения физического USB
        usb_attr = dev.usb_info or dev.extra.get("usb")
        if not usb_attr or not str(usb_attr).strip():
            return UsbPollResult(is_reliable=True, is_connected=False)

        # 4. Положительный целочисленный transport_id
        tid = dev.transport_id or dev.extra.get("transport_id")
        if not re.fullmatch(r"[1-9][0-9]*", str(tid or "").strip()):
            return UsbPollResult(is_reliable=True, is_connected=False)

        # 5. Готовность устройства
        is_conn = (dev.state.lower() == "device" and getattr(dev, "is_ready", True))
        return UsbPollResult(is_reliable=True, is_connected=is_conn)

    except Exception:
        return UsbPollResult(is_reliable=False, is_connected=False)


def default_run_diagnostics(
    db_path: Path | str,
    serials: list[str],
    *,
    check_frame: bool = False,
) -> dict[str, Any]:
    """Штатный запуск USB-диагностики через desktop.readiness_runtime."""
    from desktop.readiness_runtime import run_diagnostics

    return run_diagnostics(db_path, serials, check_frame=check_frame)


def default_get_run(db_path: Path | str, run_id: str) -> dict[str, Any] | None:
    """Чтение сохранённого запуска из SQLite через desktop.run_store."""
    from desktop.run_store import RunStore

    with RunStore(str(db_path)) as store:
        return store.get_run(run_id)


def check_no_companion_conflicts(target_path: Path, target_name: str = "файла") -> None:
    """Проверяет отсутствие конфликтующих сопутствующих файлов (-wal, -shm, -journal, .lock)."""
    resolved = target_path.resolve()
    for ext in COMPANION_CONFLICT_SUFFIXES:
        companion_appended = Path(str(resolved) + ext)
        if companion_appended.exists():
            raise ValueError(
                f"Обнаружен конфликтующий служебный файл {companion_appended} для {target_name} {resolved}."
            )
        if ext.startswith("."):
            companion_suffixed = resolved.with_suffix(ext)
            if companion_suffixed.exists() and companion_suffixed != resolved:
                raise ValueError(
                    f"Обнаружен конфликтующий служебный файл {companion_suffixed} для {target_name} {resolved}."
                )


def validate_output_path(output_path: Path | str, db_path: Path | str | None = None) -> Path:
    """Проверяет безопасность и отсутствие конфликтов для выходного JSONL."""
    resolved_out = Path(output_path).resolve()

    if resolved_out.exists():
        raise ValueError(
            f"Выходной файл уже существует: {resolved_out}. "
            "Регистратор создаёт файлы исключительно заново (O_EXCL). Укажите новый путь."
        )

    # Проверка недопустимых расширений самого выходного файла
    if resolved_out.suffix.lower() in FORBIDDEN_DB_SUFFIXES:
        raise ValueError(
            f"Недопустимое расширение выходного файла '{resolved_out.suffix}': {resolved_out}. "
            "Запрещены lock-файлы и служебные расширения баз данных."
        )

    # Проверка конфликтов с сопутствующими файлами -wal, -shm, -journal, .lock
    check_no_companion_conflicts(resolved_out, "выходного JSONL")

    if db_path is not None:
        resolved_db = Path(db_path).resolve()
        if resolved_out == resolved_db:
            raise ValueError(f"Путь выходного JSONL совпадает с базой данных: {resolved_out}.")

    return resolved_out


def validate_database_path(db_path: Path | str, output_path: Path | str | None = None) -> Path:
    """Проверяет безопасность пути к изолированной базе SQLite.

    Отказывается от существующих баз, штатного журнала запусков (script-runs.sqlite3),
    выходного JSONL, lock-файлов и служебных расширений (.wal, .shm, .journal, .log).
    """
    resolved_db = Path(db_path).resolve()

    # 1. Запрет существующей базы
    if resolved_db.exists():
        raise ValueError(
            f"База данных уже существует: {resolved_db}. "
            "Регистратор требует создания новой строго изолированной базы."
        )

    # 2. Запрет пересечения с выходным JSONL
    if output_path is not None:
        resolved_out = Path(output_path).resolve()
        if resolved_db == resolved_out:
            raise ValueError(f"Путь базы данных совпадает с выходным JSONL: {resolved_db}.")

    # 3. Запрет пересечения со штатным журналом
    try:
        from desktop.link_storage import get_default_storage_dir

        default_prod_db = (get_default_storage_dir() / "script-runs.sqlite3").resolve()
    except Exception:
        default_prod_db = None

    if (
        default_prod_db is not None and resolved_db == default_prod_db
    ) or resolved_db.name == "script-runs.sqlite3":
        raise ValueError(
            f"Запрещено использовать штатный журнал запусков ({resolved_db.name}): {resolved_db}. "
            "Укажите отдельный изолированный путь."
        )

    # 4. Запрет недопустимых расширений (.lock, .wal, .shm, .journal, .log)
    if resolved_db.suffix.lower() in FORBIDDEN_DB_SUFFIXES:
        raise ValueError(
            f"Недопустимое расширение базы данных '{resolved_db.suffix}': {resolved_db}. "
            "Запрещены lock-файлы и служебные расширения (.lock, .wal, .shm, .journal, .log)."
        )

    # 5. Проверка наличия конфликтующих сопутствующих файлов (-wal, -shm, -journal, .lock)
    check_no_companion_conflicts(resolved_db, "базы данных")

    return resolved_db


def reserve_sqlite_database(db_path: Path | str) -> Path:
    """Резервирует новую SQLite-базу эксклюзивно до запуска диагностики."""
    resolved_db = Path(db_path).resolve()
    resolved_db.parent.mkdir(parents=True, exist_ok=True)

    # Атомарное создание файла на диске с O_CREAT | O_EXCL
    fd = os.open(resolved_db, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
    os.close(fd)

    # Инициализация схемы базы через RunStore
    from desktop.run_store import RunStore

    with RunStore(str(resolved_db)):
        pass

    return resolved_db


class PilotRecorder:
    """Исполнитель записи пилотного прогона."""

    def __init__(
        self,
        output_file,
        *,
        db_path: Path | str,
        devices: list[str],
        track_device: str,
        desktop_pid: int | None = None,
        desktop_proc: subprocess.Popen[Any] | None = None,
        is_long: bool = False,
        runs_limit: int = 1,
        max_duration_sec: float = 300.0,
        sample_interval: float = 1.0,
        check_frame: bool = False,
        poll_interval: float = 0.5,
        desktop_shutdown_timeout: float = 60.0,
        wait_desktop_exit: bool | None = None,
        run_diagnostics_fn: Callable[..., dict[str, Any]] | None = None,
        get_run_fn: Callable[[Path | str, str], dict[str, Any] | None] | None = None,
        check_usb_fn: Callable[[str], UsbPollResult | bool | None] | None = None,
        get_rss_fn: Callable[[int], float | None] | None = None,
        is_alive_fn: Callable[[int], bool] | None = None,
        get_children_fn: Callable[[int | None], int | None] | None = None,
        get_exit_code_fn: Callable[[int], int | None] | None = None,
        validate_db: bool = True,
        reserve_db_on_start: bool = True,
    ) -> None:
        self.output_file = output_file
        self.db_path = Path(db_path)
        self.devices = list(devices)
        self.track_device = track_device
        self.desktop_proc = desktop_proc
        if desktop_proc is not None and desktop_pid is None:
            self.desktop_pid = desktop_proc.pid
        else:
            self.desktop_pid = desktop_pid
        self._get_exit_code = get_exit_code_fn
        self.is_long = is_long
        self.runs_limit = runs_limit
        self.max_duration_sec = max_duration_sec
        self.sample_interval = sample_interval
        self.check_frame = check_frame
        self.poll_interval = poll_interval
        self.desktop_shutdown_timeout = desktop_shutdown_timeout
        self.wait_desktop_exit = (
            wait_desktop_exit
            if wait_desktop_exit is not None
            else (is_long and (self.desktop_pid is not None))
        )

        output_path = getattr(output_file, "name", None)
        if validate_db:
            validate_database_path(self.db_path, output_path)

        if reserve_db_on_start and not self.db_path.exists():
            reserve_sqlite_database(self.db_path)

        self._run_diagnostics = run_diagnostics_fn or default_run_diagnostics
        self._get_run = get_run_fn or default_get_run
        self._check_usb = check_usb_fn or check_usb_device_state
        self._get_rss = get_rss_fn or get_process_rss_mb
        self._is_alive = is_alive_fn or is_process_alive
        self._get_children = get_children_fn or get_remaining_children_count

        self.start_mono: float = 0.0
        self.prev_elapsed_sec: float = 0.0
        self.interrupted: bool = False
        self.has_uncertainty: bool = False

        self.seen_run_ids: set[str] = set()
        self.crashes: int = 0
        self.lost_runs: int = 0
        self.runs_recorded: int = 0
        self.samples_recorded: int = 0

        self.last_reliable_usb_state: bool | None = None
        self.had_gap_since_last_reliable: bool = False
        self.was_desktop_alive: bool = False
        self.desktop_start_time: float | None = None
        # Словарь отслеживаемых дочерних процессов: pid -> start_time
        self.tracked_children: dict[int, float | None] = {}

    def emit_record(self, data: dict[str, Any]) -> None:
        """Записывает строку JSONL с монотонным elapsed_sec и немедленным сбросом на диск."""
        now_mono = time.monotonic()
        elapsed = round(max(self.prev_elapsed_sec, now_mono - self.start_mono), 3)
        self.prev_elapsed_sec = elapsed

        payload = {"elapsed_sec": elapsed, **data}
        line = json.dumps(payload, ensure_ascii=False) + "\n"
        self.output_file.write(line)
        self.output_file.flush()
        try:
            os.fsync(self.output_file.fileno())
        except OSError:
            pass

    def _poll_usb(self, serial: str) -> UsbPollResult:
        """Выполняет опрос USB с нормализацией результата."""
        try:
            res = self._check_usb(serial)
            if isinstance(res, UsbPollResult):
                return res
            if isinstance(res, bool):
                return UsbPollResult(is_reliable=True, is_connected=res)
            if res is None:
                return UsbPollResult(is_reliable=False, is_connected=False)
            return UsbPollResult(is_reliable=True, is_connected=bool(res))
        except Exception:
            return UsbPollResult(is_reliable=False, is_connected=False)

    def _check_usb_transitions(self) -> None:
        """Проверяет состояние USB с учётом пропусков наблюдения при сбоях ADB."""
        poll = self._poll_usb(self.track_device)
        if not poll.is_reliable:
            # Сбой ADB: фиксируем пропуск наблюдения, не генерируем ложных переходов
            self.had_gap_since_last_reliable = True
            return

        if self.had_gap_since_last_reliable:
            # Произошёл пропуск наблюдения (сбой ADB).
            # Не считаем переходы через пропуск наблюдения: обновляем базис без emit.
            self.last_reliable_usb_state = poll.is_connected
            self.had_gap_since_last_reliable = False
            return

        if self.last_reliable_usb_state is None:
            self.last_reliable_usb_state = poll.is_connected
            return

        if self.last_reliable_usb_state is True and poll.is_connected is False:
            self.emit_record({"type": "disconnect"})
            self.last_reliable_usb_state = False
        elif self.last_reliable_usb_state is False and poll.is_connected is True:
            self.emit_record({"type": "reconnect"})
            self.last_reliable_usb_state = True

    def _track_desktop_children(self) -> None:
        """Регистрирует замеченные дочерние процессы Desktop по PID и времени старта."""
        if self.desktop_pid is not None and self.was_desktop_alive:
            children = get_process_children_pids(self.desktop_pid)
            if children:
                for c_pid in children:
                    if c_pid not in self.tracked_children:
                        self.tracked_children[c_pid] = get_process_start_time(c_pid)

    def _is_child_alive_matching(self, pid: int, expected_start: float | None) -> bool:
        """Проверяет, жив ли конкретный дочерний процесс (учитывая переиспользование PID)."""
        if not self._is_alive(pid):
            return False
        if expected_start is not None:
            cur_start = get_process_start_time(pid)
            if cur_start is not None and cur_start != expected_start:
                # PID переиспользован другим процессом!
                return False
        return True

    def _poll_desktop_exit(self) -> tuple[bool, int | None, bool]:
        """Опрашивает статус завершения наблюдаемого процесса Desktop.

        Возвращает кортеж: (is_alive, exit_code, is_managed)
        - is_alive (bool): процесс всё ещё активен.
        - exit_code (int | None): полученный код выхода от ОС (если процесс завершился и управляем).
        - is_managed (bool): является ли процесс управляемым (код выхода доступен от ОС).
        """
        if self.desktop_pid is None and self.desktop_proc is None:
            return False, 0, True

        # 1. Если передан объект Popen управляемого подпроцесса
        if self.desktop_proc is not None:
            ret = self.desktop_proc.poll()
            if ret is None:
                return True, None, True
            return False, ret, True

        # 2. Если передан кастомный колбэк проверки кода выхода
        if self._get_exit_code is not None:
            ret = self._get_exit_code(self.desktop_pid)
            if ret is None:
                alive = self._is_alive(self.desktop_pid)
                if alive:
                    return True, None, True
                return False, None, False
            return False, ret, True

        # 3. Попытка через прямой системный вызов os.waitpid для дочерних процессов
        if self.desktop_pid is not None:
            try:
                w_pid, status = os.waitpid(self.desktop_pid, os.WNOHANG)
                if w_pid == 0:
                    return True, None, True
                code = os.waitstatus_to_exitcode(status)
                return False, code, True
            except ChildProcessError:
                # Внешний PID: не дочерний процесс
                alive = self._is_alive(self.desktop_pid)
                if alive:
                    return True, None, False
                return False, None, False
            except Exception:
                alive = self._is_alive(self.desktop_pid)
                if alive:
                    return True, None, False
                return False, None, False

        return False, 0, True

    def _wait_for_desktop_shutdown(self) -> tuple[str, int | None]:
        """Ожидает штатного закрытия Desktop оператором в пределах desktop_shutdown_timeout.

        Возвращает кортеж: (outcome, exit_code)
        outcome:
        - "clean": штатное завершение подтверждено ОС (код выхода 0).
        - "crash": подтверждённое аварийное завершение (код выхода != 0).
        - "external_disappeared": внешний PID исчез, код выхода ОС недоступен.
        - "timeout": процесс остаётся активным по истечении тайм-аута.
        - "reused": PID переиспользован другим процессом.
        - "already_dead": процесс уже был мёртв до ожидания.
        - "no_desktop": наблюдение не велось.
        """
        if self.desktop_pid is None and self.desktop_proc is None:
            return "no_desktop", 0

        if not self.was_desktop_alive:
            return "already_dead", None

        deadline = time.monotonic() + self.desktop_shutdown_timeout
        print(
            f"Ожидание штатного закрытия Desktop (PID {self.desktop_pid}) оператором "
            f"(тайм-аут: {self.desktop_shutdown_timeout:.1f} с)...",
            file=sys.stderr,
        )

        while True:
            # 1. Проверяем переиспользование PID
            reused = False
            if self.desktop_pid is not None and self.desktop_start_time is not None:
                if self._is_alive(self.desktop_pid):
                    cur_start = get_process_start_time(self.desktop_pid)
                    if cur_start is not None and cur_start != self.desktop_start_time:
                        reused = True

            if reused:
                self.was_desktop_alive = False
                print(
                    f"Предупреждение: Наблюдаемый процесс Desktop (PID {self.desktop_pid}) аварийно завершился (PID переиспользован).",
                    file=sys.stderr,
                )
                return "reused", None

            # 2. Опрашиваем статус завершения и код выхода
            is_alive, exit_code, is_managed = self._poll_desktop_exit()

            if not is_alive:
                self.was_desktop_alive = False
                if is_managed:
                    if exit_code == 0:
                        print(
                            f"Штатное завершение Desktop (PID {self.desktop_pid}) подтверждено ОС (код выхода 0).",
                            file=sys.stderr,
                        )
                        return "clean", 0
                    else:
                        print(
                            f"Предупреждение: Подтверждено аварийное завершение процесса Desktop (PID {self.desktop_pid}) "
                            f"с кодом выхода {exit_code} (учтено как сбой).",
                            file=sys.stderr,
                        )
                        return "crash", exit_code
                else:
                    # Внешний PID: доступно только наблюдение его исчезновения
                    print(
                        f"Предупреждение: Для внешнего PID {self.desktop_pid} доступно только наблюдение его исчезновения; "
                        "код выхода ОС недоступен для подтверждения штатного закрытия. "
                        "Запись shutdown отменена (сохранён неполный журнал).",
                        file=sys.stderr,
                    )
                    return "external_disappeared", None

            if time.monotonic() >= deadline:
                break

            time.sleep(min(0.05, max(0.005, deadline - time.monotonic())))

        # Тайм-аут истёк, Desktop всё ещё жив
        print(
            f"Предупреждение: Процесс Desktop (PID {self.desktop_pid}) остаётся активным после окончания наблюдения. "
            "Запись shutdown отменена (сохранён неполный журнал).",
            file=sys.stderr,
        )
        return "timeout", None

    def _process_diagnostic_report(
        self, report: dict[str, Any] | None, is_finalizing: bool = False
    ) -> None:
        """Учитывает завершённый запуск и сверяет его со стабильным ID в SQLite.

        Обрабатывает результат ровно один раз. Если итог нельзя подтвердить,
        оставляет журнал неполным (has_uncertainty = True).
        """
        if report is None:
            self.has_uncertainty = True
            self.lost_runs += 1
            return

        run_id = report.get("run_id")
        if not run_id or not isinstance(run_id, str):
            self.has_uncertainty = True
            self.lost_runs += 1
            return

        if run_id in self.seen_run_ids:
            # Повторяющийся результат: учитываем ровно один раз!
            return

        # Сверяем результат напрямую с базой SQLite
        try:
            saved_run = self._get_run(self.db_path, run_id)
        except Exception as exc:
            self.has_uncertainty = True
            self.lost_runs += 1
            print(f"Ошибка подтверждения запуска {run_id} в SQLite: {exc}", file=sys.stderr)
            return

        if saved_run is None:
            self.lost_runs += 1
            self.seen_run_ids.add(run_id)
            if is_finalizing:
                self.has_uncertainty = True
            print(f"Запуск {run_id} не найден в SQLite (потерянный запуск)", file=sys.stderr)
            return

        # Сверка стабильного ID
        saved_id = saved_run.get("run_id")
        if saved_id != run_id:
            self.has_uncertainty = True
            self.lost_runs += 1
            print(
                f"Несовпадение идентификатора запуска в SQLite: ожидался {run_id}, получен {saved_id}",
                file=sys.stderr,
            )
            return

        status = saved_run.get("status")
        if status in NON_TERMINAL_RUN_STATUSES:
            # Нетерминальный статус (queued, running): нельзя подтвердить завершение запуска!
            self.has_uncertainty = True
            print(
                f"Запуск {run_id} имеет нетерминальный статус '{status}' в SQLite.",
                file=sys.stderr,
            )
            return

        if status not in ALLOWED_RUN_STATUSES:
            self.has_uncertainty = True
            print(f"Запуск {run_id} имеет недопустимый статус '{status}'.", file=sys.stderr)
            return

        # Запуск валиден, принят, подтверждён и учтён ровно один раз
        self.emit_record({"type": "run", "status": status})
        self.seen_run_ids.add(run_id)
        self.runs_recorded += 1

    def run(self) -> dict[str, Any]:
        """Основной цикл записи пилотного прогона."""
        self.start_mono = time.monotonic()
        self.prev_elapsed_sec = 0.0
        self.has_uncertainty = False

        # 1. Стартовая запись
        self.emit_record({"type": "start"})

        # Инициализация наблюдения за процессом Desktop
        self.desktop_start_time = None
        if self.desktop_pid is not None:
            self.was_desktop_alive = self._is_alive(self.desktop_pid)
            if not self.was_desktop_alive:
                self.crashes += 1
                print(
                    f"Предупреждение: Указанный процесс Desktop (PID {self.desktop_pid}) не найден или не запущен.",
                    file=sys.stderr,
                )
            else:
                self.desktop_start_time = get_process_start_time(self.desktop_pid)
                initial_rss = self._get_rss(self.desktop_pid)
                if initial_rss is not None and initial_rss > 0:
                    self.emit_record({"type": "sample", "rss_mb": initial_rss})
                    self.samples_recorded += 1
                else:
                    print(
                        f"Предупреждение: Метрика RSS недоступна для PID {self.desktop_pid}.",
                        file=sys.stderr,
                    )
        else:
            print("Предупреждение: PID Desktop не указан (--desktop-pid). Замеры RSS отключены.", file=sys.stderr)

        # Начальное состояние USB отслеживаемого телефона
        initial_poll = self._poll_usb(self.track_device)
        if initial_poll.is_reliable:
            self.last_reliable_usb_state = initial_poll.is_connected
            self.had_gap_since_last_reliable = False
        else:
            self.last_reliable_usb_state = None
            self.had_gap_since_last_reliable = True

        # Распределение диагностик во времени
        if self.is_long:
            diagnostic_interval = self.max_duration_sec / max(1, self.runs_limit)
        else:
            diagnostic_interval = 0.0

        runs_started = 0
        next_diagnostic_time = self.start_mono
        last_sample_time = self.start_mono

        # Фоновый пул для выполнения сценария без параллельных диагностик (ровно 1 рабочий поток)
        executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix="pilot_diag")
        active_future: Future | None = None

        try:
            while not self.interrupted:
                now = time.monotonic()
                elapsed = now - self.start_mono

                # Проверка предельной длительности наблюдения
                if elapsed >= self.max_duration_sec:
                    break

                # В коротком режиме выход по достижению лимита запусков
                if not self.is_long:
                    if (self.runs_recorded + self.lost_runs) >= self.runs_limit and active_future is None:
                        break

                # А. Контроль живучести процесса Desktop и переиспользования PID
                if self.desktop_pid is not None and self.was_desktop_alive:
                    if self.desktop_proc is not None:
                        # Проверка PID не отличает уже вышедший дочерний процесс от живого.
                        alive = self.desktop_proc.poll() is None
                    else:
                        alive = self._is_alive(self.desktop_pid)
                    reused = False
                    if alive and self.desktop_start_time is not None:
                        cur_start = get_process_start_time(self.desktop_pid)
                        if cur_start is not None and cur_start != self.desktop_start_time:
                            reused = True
                    if not alive or reused:
                        self.crashes += 1
                        self.was_desktop_alive = False
                        print(
                            f"Предупреждение: Наблюдаемый процесс Desktop (PID {self.desktop_pid}) аварийно завершился"
                            f"{' (PID переиспользован)' if reused else ''}.",
                            file=sys.stderr,
                        )

                # Б. Периодический замер RSS (независимо от медленной диагностики)
                if self.desktop_pid is not None and self.was_desktop_alive:
                    if (now - last_sample_time) >= self.sample_interval:
                        rss = self._get_rss(self.desktop_pid)
                        if rss is not None and rss > 0:
                            self.emit_record({"type": "sample", "rss_mb": rss})
                            self.samples_recorded += 1
                            last_sample_time = now

                # В. Отслеживание дочерних процессов Desktop
                self._track_desktop_children()

                # Г. Отслеживание USB-переходов целевого телефона (независимо от диагностики)
                self._check_usb_transitions()

                # Д. Сбор результатов завершённой фоновой диагностики
                if active_future is not None and active_future.done():
                    try:
                        report = active_future.result()
                        self._process_diagnostic_report(report)
                    except KeyboardInterrupt:
                        self.interrupted = True
                        break
                    except Exception as exc:
                        self.has_uncertainty = True
                        self.lost_runs += 1
                        print(f"Ошибка выполнения диагностики: {exc}", file=sys.stderr)
                    active_future = None
                    next_diagnostic_time = max(time.monotonic(), next_diagnostic_time + diagnostic_interval)

                # Е. Запуск очередной диагностики строго по расписанию и без параллелизма
                if (
                    active_future is None
                    and not self.interrupted
                    and runs_started < self.runs_limit
                    and now >= next_diagnostic_time
                ):
                    runs_started += 1
                    active_future = executor.submit(
                        self._run_diagnostics,
                        self.db_path,
                        self.devices,
                        check_frame=self.check_frame,
                    )

                # Проверка выхода для короткого режима
                if not self.is_long:
                    if (self.runs_recorded + self.lost_runs) >= self.runs_limit and active_future is None:
                        break

                # Ж. Адаптивная пауза / ожидание готовности фоновой задачи
                remaining_time = max(0.001, self.max_duration_sec - (time.monotonic() - self.start_mono))
                wait_step = min(self.poll_interval, remaining_time)

                if active_future is not None:
                    if not active_future.done():
                        try:
                            active_future.result(timeout=wait_step)
                        except TimeoutError:
                            pass
                        except KeyboardInterrupt:
                            self.interrupted = True
                            break
                        except Exception:
                            pass
                else:
                    time.sleep(wait_step)

        except KeyboardInterrupt:
            self.interrupted = True
        finally:
            # На дедлайне или при отмене обрабатываем результат уже запущенной диагностики ровно один раз
            if active_future is not None:
                try:
                    report = active_future.result(timeout=10.0 if self.interrupted else 30.0)
                    self._process_diagnostic_report(report, is_finalizing=True)
                except KeyboardInterrupt:
                    self.interrupted = True
                    self.has_uncertainty = True
                except Exception as exc:
                    self.has_uncertainty = True
                    self.lost_runs += 1
                    print(f"Ошибка или таймаут ожидания завершения фоновой диагностики: {exc}", file=sys.stderr)
                finally:
                    active_future = None

            executor.shutdown(wait=False)

        # Финальная проверка состояния USB перед остановкой
        self._check_usb_transitions()

        # Контрольный замер RSS перед остановкой
        if self.desktop_pid is not None and self.was_desktop_alive:
            final_rss = self._get_rss(self.desktop_pid)
            if final_rss is not None and final_rss > 0:
                self.emit_record({"type": "sample", "rss_mb": final_rss})
                self.samples_recorded += 1

        # Ожидание закрытия Desktop оператором в режиме --long
        shutdown_outcome = "no_wait"
        exit_code = None
        if self.wait_desktop_exit:
            shutdown_outcome, exit_code = self._wait_for_desktop_shutdown()

        if shutdown_outcome == "crash":
            # Подтверждённое аварийное завершение управляемого процесса (код выхода != 0)
            self.crashes += 1
            raw_children = self._get_children(self.desktop_pid)
            if raw_children is None:
                final_children = None
            else:
                living_orphans = 0
                for c_pid, c_start in self.tracked_children.items():
                    if self._is_child_alive_matching(c_pid, c_start):
                        living_orphans += 1
                final_children = max(raw_children, living_orphans)

        elif shutdown_outcome in ("timeout", "external_disappeared", "reused"):
            # Процесс жив, либо внешний PID без кода выхода, либо PID переиспользован -> итог неполный
            self.has_uncertainty = True
            final_children = None
            if shutdown_outcome == "reused":
                self.crashes += 1

        else:
            # shutdown_outcome in ("clean", "no_desktop", "no_wait", "already_dead")
            raw_children = self._get_children(self.desktop_pid)
            if raw_children is None:
                final_children = None
            else:
                living_orphans = 0
                for c_pid, c_start in self.tracked_children.items():
                    if self._is_child_alive_matching(c_pid, c_start):
                        living_orphans += 1
                final_children = max(raw_children, living_orphans)

        # При недоступности метрик или неопределённости не пишем искусственный shutdown
        if final_children is None or self.has_uncertainty:
            print(
                "Предупреждение: Итоговые метрики недоступны или обнаружена неопределённость при валидации. "
                "Запись shutdown пропущена (сохранён неполный журнал).",
                file=sys.stderr,
            )
            has_shutdown = False
        else:
            self.emit_record({
                "type": "shutdown",
                "crashes": self.crashes,
                "lost_runs": self.lost_runs,
                "remaining_children": final_children,
            })
            has_shutdown = True

        duration = self.prev_elapsed_sec
        return {
            "duration_sec": duration,
            "runs_recorded": self.runs_recorded,
            "samples_recorded": self.samples_recorded,
            "crashes": self.crashes,
            "lost_runs": self.lost_runs,
            "remaining_children": final_children,
            "interrupted": self.interrupted,
            "has_shutdown": has_shutdown,
        }


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    """Разбирает аргументы командной строки регистратора."""
    parser = argparse.ArgumentParser(
        description="Регистратор USB-пилота DroidHub Desktop (формирует soak JSONL).",
        epilog="Пример: python scripts/record_desktop_pilot.py --database data/runs.sqlite3 --output soak.jsonl --device DEV_1 --confirm DEV_1 --quick",
    )
    parser.add_argument(
        "--database",
        "--db",
        type=Path,
        required=True,
        help="Путь к новому изолированному SQLite-журналу запусков",
    )
    parser.add_argument(
        "--output",
        "-o",
        type=Path,
        required=True,
        help="Путь к новому выходному JSONL-файлу (создаётся строго эксклюзивно)",
    )
    parser.add_argument(
        "--device",
        nargs="+",
        action=FlattenAction,
        required=True,
        help="Точный серийный номер USB-телефона (можно указывать несколько раз или через пробел)",
    )
    parser.add_argument(
        "--confirm",
        nargs="+",
        action=FlattenAction,
        required=True,
        help="Повтор списка устройств для подтверждения оператором",
    )
    parser.add_argument(
        "--track-device",
        type=str,
        default=None,
        help="Серийный номер устройства для отслеживания USB-переходов (по умолчанию: первое из --device)",
    )
    parser.add_argument(
        "--desktop-pid",
        "--pid",
        type=int,
        default=None,
        help="PID процесса Desktop для замера памяти RSS",
    )
    parser.add_argument(
        "--desktop-command",
        "--desktop-cmd",
        type=str,
        default=None,
        help="Команда запуска DroidHub Desktop как управляемого подпроцесса (обеспечивает проверку кода выхода ОС при завершении)",
    )

    mode_group = parser.add_mutually_exclusive_group()
    mode_group.add_argument(
        "--quick",
        "--short",
        action="store_true",
        help="Короткий режим проверки (1 запуск, быстрый выход)",
    )
    mode_group.add_argument(
        "--long",
        action="store_true",
        help="Явно включаемый длительный режим пилота (по умолчанию: 100 запусков или 8 часов)",
    )

    parser.add_argument(
        "--runs",
        type=int,
        default=None,
        help="Количество запусков (по умолчанию: 1 для --quick, 100 для --long)",
    )
    parser.add_argument(
        "--duration-hours",
        type=float,
        default=None,
        help="Максимальная длительность прогона в часах (по умолчанию: 8.0 для --long, без ограничения для --quick)",
    )
    parser.add_argument(
        "--sample-interval",
        type=float,
        default=None,
        help="Интервал замера RSS в секундах (по умолчанию: 1.0 для --quick, 60.0 для --long)",
    )
    parser.add_argument(
        "--check-frame",
        action="store_true",
        help="Декодировать один PNG-кадр в сценарии USB-диагностики",
    )
    parser.add_argument(
        "--poll-interval",
        type=float,
        default=0.5,
        help="Интервал цикла опроса USB в секундах (по умолчанию: 0.5)",
    )
    parser.add_argument(
        "--desktop-shutdown-timeout",
        type=float,
        default=60.0,
        help="Тайм-аут ожидания штатного закрытия Desktop оператором в секундах (по умолчанию: 60.0)",
    )
    parser.add_argument(
        "--wait-desktop-exit",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Ожидать завершения Desktop перед финализацией (по умолчанию: True для --long, False для --quick)",
    )

    return parser.parse_args(argv)


def main(
    argv: Sequence[str] | None = None,
    *,
    run_diagnostics_fn: Callable[..., dict[str, Any]] | None = None,
    get_run_fn: Callable[[Path | str, str], dict[str, Any] | None] | None = None,
    check_usb_fn: Callable[[str], UsbPollResult | bool | None] | None = None,
    get_rss_fn: Callable[[int], float | None] | None = None,
    is_alive_fn: Callable[[int], bool] | None = None,
    get_children_fn: Callable[[int | None], int | None] | None = None,
) -> int:
    """Точка входа CLI регистратора пилота."""
    try:
        args = parse_args(argv)
    except SystemExit as exc:
        return exc.code

    # 1. Валидация и подтверждение серийных номеров
    raw_devices = [s.strip() for s in (args.device or []) if s.strip()]
    raw_confirm = [s.strip() for s in (args.confirm or []) if s.strip()]

    if not raw_devices:
        print("Ошибка: Список целевых устройств (--device) не может быть пустым.", file=sys.stderr)
        return 1

    devices = sorted(set(raw_devices))
    confirm = sorted(set(raw_confirm))

    if devices != confirm:
        print(
            "Ошибка: Подтверждение (--confirm) не совпадает со списком устройств (--device):\n"
            f"  --device:  {devices}\n"
            f"  --confirm: {confirm}",
            file=sys.stderr,
        )
        return 1

    track_device = args.track_device or devices[0]
    if track_device not in devices:
        print(
            f"Ошибка: Отслеживаемое устройство ({track_device}) должно входить в список целевых: {devices}",
            file=sys.stderr,
        )
        return 1

    # 2. Настройка параметров режима
    is_long = bool(args.long)
    if is_long:
        runs_limit = args.runs if args.runs is not None else 100
        max_duration_sec = (args.duration_hours if args.duration_hours is not None else 8.0) * 3600.0
        sample_interval = args.sample_interval if args.sample_interval is not None else 60.0
    else:
        # Короткий режим по умолчанию
        runs_limit = args.runs if args.runs is not None else 1
        max_duration_sec = (args.duration_hours if args.duration_hours is not None else 0.05) * 3600.0
        sample_interval = args.sample_interval if args.sample_interval is not None else 1.0

    output_path = Path(args.output).resolve()
    db_path = Path(args.database).resolve()

    # 3. Валидация изолированного пути к SQLite и конфликтов JSONL
    try:
        validate_database_path(db_path, output_path)
        validate_output_path(output_path, db_path)
    except ValueError as exc:
        print(f"Ошибка проверки путей: {exc}", file=sys.stderr)
        return 1

    # 4. Эксклюзивное резервирование базы SQLite до запуска диагностики
    try:
        reserve_sqlite_database(db_path)
    except Exception as exc:
        print(f"Ошибка эксклюзивного резервирования базы данных {db_path}: {exc}", file=sys.stderr)
        return 1

    # 5. Эксклюзивное открытие выходного файла
    try:
        output_path.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(output_path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        output_file = os.fdopen(fd, "w", encoding="utf-8")
    except Exception as exc:
        print(f"Ошибка создания выходного файла {output_path}: {exc}", file=sys.stderr)
        return 1

    desktop_proc: subprocess.Popen[Any] | None = None
    desktop_pid = args.desktop_pid

    if getattr(args, "desktop_command", None):
        import shlex
        cmd_args = shlex.split(args.desktop_command)
        print(f"Запуск управляемого процесса Desktop: {cmd_args}...", file=sys.stderr)
        try:
            desktop_proc = subprocess.Popen(cmd_args)
            desktop_pid = desktop_proc.pid
            print(f"Управляемый процесс Desktop запущен (PID {desktop_pid}).", file=sys.stderr)
        except Exception as exc:
            print(f"Ошибка запуска Desktop по команде '{args.desktop_command}': {exc}", file=sys.stderr)
            output_file.close()
            return 1
    elif desktop_pid is not None:
        print(
            f"Наблюдение за внешним PID {desktop_pid} "
            "(внимание: для внешнего PID код выхода ОС недоступен; для подтверждения штатного закрытия используйте --desktop-command).",
            file=sys.stderr,
        )

    recorder = PilotRecorder(
        output_file,
        db_path=db_path,
        devices=devices,
        track_device=track_device,
        desktop_pid=desktop_pid,
        desktop_proc=desktop_proc,
        is_long=is_long,
        runs_limit=runs_limit,
        max_duration_sec=max_duration_sec,
        sample_interval=sample_interval,
        check_frame=args.check_frame,
        poll_interval=args.poll_interval,
        desktop_shutdown_timeout=args.desktop_shutdown_timeout,
        wait_desktop_exit=args.wait_desktop_exit,
        run_diagnostics_fn=run_diagnostics_fn,
        get_run_fn=get_run_fn,
        check_usb_fn=check_usb_fn,
        get_rss_fn=get_rss_fn,
        is_alive_fn=is_alive_fn,
        get_children_fn=get_children_fn,
        validate_db=False,  # Уже провалидировано выше
        reserve_db_on_start=False,  # Уже зарезервировано выше
    )

    # Обработчики сигналов прерывания
    def _sig_handler(_sig, _frame):
        recorder.interrupted = True

    prev_sigint = signal.signal(signal.SIGINT, _sig_handler)
    prev_sigterm = signal.signal(signal.SIGTERM, _sig_handler)

    print("=" * 72)
    print("Регистратор USB-пилота DroidHub Desktop")
    print("=" * 72)
    print(f"Режим:          {'ДЛИННЫЙ (soak)' if is_long else 'КОРОТКИЙ (quick/smoke)'}")
    print(f"База данных:    {db_path}")
    print(f"Выходной JSONL: {output_path}")
    print(f"Устройств:      {len(devices)} (отслеживание USB: {track_device})")
    print(f"Лимит запусков: {runs_limit}, макс. время: {max_duration_sec:.1f} с")
    if desktop_pid:
        print(f"Desktop PID:    {desktop_pid}{' (управляемый)' if desktop_proc else ' (внешний)'}")
    print("-" * 72)

    try:
        summary = recorder.run()
    finally:
        try:
            output_file.close()
        except Exception:
            pass
        signal.signal(signal.SIGINT, prev_sigint)
        signal.signal(signal.SIGTERM, prev_sigterm)
        if desktop_proc is not None and desktop_proc.poll() is None:
            print(f"Управляемый процесс Desktop (PID {desktop_proc.pid}) остался активным.", file=sys.stderr)

    print("-" * 72)
    print("Запись завершена.")
    print(f"Длительность:       {summary['duration_sec']:.2f} с")
    print(f"Учтено запусков:    {summary['runs_recorded']}")
    print(f"Замеров RSS:        {summary['samples_recorded']}")
    print(f"Сбоев Desktop:      {summary['crashes']}")
    print(f"Потерянных запусков: {summary['lost_runs']}")
    print(f"Дочерних процессов: {summary['remaining_children']}")
    print(f"Запись shutdown:    {'Да' if summary['has_shutdown'] else 'Нет (неполный журнал)'}")
    print(f"Прервано вручную:   {'Да' if summary['interrupted'] else 'Нет'}")
    print(f"Выходной файл:      {output_path}")
    print("=" * 72)

    return 0


if __name__ == "__main__":
    sys.exit(main())
