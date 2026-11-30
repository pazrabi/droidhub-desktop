"""Менеджер процессов scrcpy для управления нативными окнами устройств."""

from __future__ import annotations

import atexit
import logging
import os
import subprocess
import threading
import time
from collections import deque
from collections.abc import Callable
from contextlib import ExitStack
from dataclasses import dataclass, field

from desktop.adb_client import AdbClient, AdbClientError
from desktop.device_input import DeviceInputBusyError, claim_device_input, retain_device_input
from desktop.input_journal import InputJournalError
from desktop.process_flags import NO_CONSOLE
from desktop.readiness_scenario import ProbeError
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.usb_proxy import USBProxyError, _capture_proxy_inventory, _target


logger = logging.getLogger(__name__)


@dataclass
class ScrcpySession:
    """Информация о запущенном процессе scrcpy."""
    serial: str
    process: subprocess.Popen
    start_time: float
    window_title: str
    last_error: str | None = None
    stderr_lines: deque[str] = field(default_factory=lambda: deque(maxlen=50))
    reader_thread: threading.Thread | None = None
    release_input: Callable[[], None] | None = field(default=None, repr=False)

    def is_running(self) -> bool:
        """Проверяет, работает ли процесс в данный момент."""
        return self.process.poll() is None

    @property
    def exit_code(self) -> int | None:
        """Возвращает код завершения процесса, если он завершился."""
        return self.process.poll()


class ScrcpyManager:
    """Управление жизненным циклом процессов scrcpy без shell=True.

    Гарантирует:
    - Запуск списком аргументов с явным -s <serial>
    - Защиту от повторного запуска scrcpy для одного и того же устройства
    - Корректную остановку процессов при закрытии приложения
    - Обработку отключения устройств
    - Потокобезопасность без блокировок при ожидании процессов
    """

    def __init__(self, scrcpy_path: str = "scrcpy", adb_path: str | None = None) -> None:
        self.scrcpy_path = scrcpy_path
        self.adb_path = adb_path
        self._sessions: dict[str, ScrcpySession] = {}
        self._lock = threading.Lock()
        self._in_flight: dict[str, subprocess.Popen | None] = {}
        self._cancelled: set[str] = set()
        self._stopping: bool = False
        # Автоматическая очистка всех процессов при выходе из Python
        atexit.register(self.stop_all)

    def set_scrcpy_path(self, path: str) -> None:
        """Обновляет путь к исполняемому файлу scrcpy."""
        with self._lock:
            self.scrcpy_path = path

    def is_running(self, serial: str) -> bool:
        """Проверяет, открыто ли окно scrcpy для данного устройства."""
        with self._lock:
            if serial in self._cancelled:
                return False
            session = self._sessions.get(serial)
            if session is not None and session.is_running():
                return True
            proc = self._in_flight.get(serial)
            if proc is not None:
                return proc.poll() is None
            return False

    def get_session(self, serial: str) -> ScrcpySession | None:
        """Возвращает информацию о сессии устройства."""
        with self._lock:
            return self._sessions.get(serial)

    def get_active_serials(self) -> set[str]:
        """Возвращает множество серийных номеров с активными процессами scrcpy."""
        with self._lock:
            sessions = list(self._sessions.items())
        active: set[str] = set()
        for serial, session in sessions:
            if session.is_running():
                active.add(serial)
        return active

    def start(
        self,
        serial: str,
        title: str | None = None,
        extra_args: list[str] | None = None,
        *, expected_usb: tuple[str, str] | None = None,
    ) -> tuple[bool, str | None]:
        if not serial:
            return False, "Серийный номер устройства не указан."
        previous = self.get_session(serial)
        if previous is not None and not previous.is_running() and previous.release_input is not None:
            previous.release_input()
        try:
            with ExitStack() as owner:
                owner.enter_context(claim_device_input(serial))
                if expected_usb is not None:
                    adb = AdbClient(self.adb_path or "adb")
                    devices, instance = _capture_proxy_inventory(adb)
                    if (_target(devices, serial), instance) != expected_usb:
                        return False, "USB-подключение изменилось. Обновите список устройств."
                    try:
                        USBReadinessProbe(
                            adb.adb_path, transport_ids={serial: expected_usb[0]},
                            adb_server_instance=expected_usb[1],
                        ).check_usb_identity(serial, timeout=3.0)
                    except ProbeError:
                        return False, "USB-подключение изменилось. Обновите список устройств."
                ok, error = self._start_window(serial, title, extra_args)
                if ok:
                    session = self.get_session(serial)
                    session.release_input = retain_device_input(session.process, owner.pop_all())
                return ok, error
        except DeviceInputBusyError as exc:
            with self._lock:
                session = self._sessions.get(serial)
                if serial in self._in_flight or (session and session.is_running()):
                    return False, f"Окно scrcpy для устройства '{serial}' уже запущено."
            return False, str(exc)
        except (AdbClientError, USBProxyError, InputJournalError, OSError) as exc:
            return False, str(exc)

    def _start_window(
        self,
        serial: str,
        title: str | None = None,
        extra_args: list[str] | None = None,
    ) -> tuple[bool, str | None]:
        """Запускает отдельное управляемое окно scrcpy для указанного устройства.

        Возвращает: (успех: bool, сообщение_об_ошибке: str | None)
        """
        if not serial:
            return False, "Серийный номер устройства не указан."

        with self._lock:
            if self._stopping:
                return False, "Менеджер scrcpy останавливается."

            if serial in self._cancelled:
                self._cancelled.discard(serial)
                return False, "Запуск scrcpy был отменен."

            # Защита от дублирования запуска
            session = self._sessions.get(serial)
            if (session and session.is_running()) or serial in self._in_flight:
                return False, f"Окно scrcpy для устройства '{serial}' уже запущено."

            # Резервируем in-flight до Popen для предотвращения гонок start vs stop
            self._in_flight[serial] = None
            scrcpy_bin = self.scrcpy_path
            adb_bin = self.adb_path

        # Подготовка аргументов (строго списком, без shell=True)
        window_title = f"DroidHub: {title or serial}"
        cmd: list[str] = [
            scrcpy_bin,
            "-s",
            serial,
            f"--window-title={window_title}",
            "--max-size=720",
            "--no-audio",
        ]
        if extra_args:
            cmd.extend(extra_args)

        with self._lock:
            if serial in self._cancelled or self._stopping:
                self._cancelled.discard(serial)
                self._in_flight.pop(serial, None)
                return False, "Запуск scrcpy был отменен."

        try:
            # Запуск процесса без shell=True с UTF-8 кодировкой
            proc = subprocess.Popen(
                cmd,
                shell=False,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
                errors="replace",
                env={**os.environ, "ADB": adb_bin} if adb_bin else None,
                **NO_CONSOLE,
            )
        except FileNotFoundError:
            with self._lock:
                self._in_flight.pop(serial, None)
                self._cancelled.discard(serial)
            return (
                False,
                f"Исполняемый файл scrcpy не найден по пути: '{scrcpy_bin}'. "
                "Установите scrcpy или укажите верный путь в настройках.",
            )
        except Exception as exc:
            with self._lock:
                self._in_flight.pop(serial, None)
                self._cancelled.discard(serial)
            return False, f"Не удалось запустить scrcpy: {exc}"

        was_cancelled = False
        with self._lock:
            if serial in self._cancelled or self._stopping:
                self._cancelled.discard(serial)
                self._in_flight.pop(serial, None)
                was_cancelled = True
            else:
                self._in_flight[serial] = proc

        if was_cancelled:
            try:
                proc.terminate()
                proc.wait(timeout=0.5)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass
            try:
                if proc.stderr and hasattr(proc.stderr, "close"):
                    proc.stderr.close()
            except Exception:
                pass
            return False, "Запуск scrcpy был отменен."

        stderr_lines: deque[str] = deque(maxlen=50)

        def _drain_stderr() -> None:
            try:
                pipe = proc.stderr
                if pipe:
                    for line in pipe:
                        if isinstance(line, str):
                            stderr_lines.append(line.rstrip("\r\n"))
            except Exception:
                pass

        reader_thread = threading.Thread(
            target=_drain_stderr,
            name=f"scrcpy-stderr-{serial}",
            daemon=True,
        )
        reader_thread.start()

        # Короткая пауза для проверки немедленного падения (без удержания блокировки!)
        time.sleep(0.3)
        exit_code = proc.poll()

        was_cancelled = False
        with self._lock:
            if serial in self._cancelled or self._stopping:
                self._cancelled.discard(serial)
                self._in_flight.pop(serial, None)
                was_cancelled = True

        if was_cancelled:
            try:
                proc.terminate()
                proc.wait(timeout=0.5)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass
            if reader_thread.is_alive():
                reader_thread.join(timeout=0.2)
            try:
                if proc.stderr and hasattr(proc.stderr, "close"):
                    proc.stderr.close()
            except Exception:
                pass
            return False, "Запуск scrcpy был отменен."

        if exit_code is not None:
            with self._lock:
                self._in_flight.pop(serial, None)
                self._cancelled.discard(serial)
            reader_thread.join(timeout=0.2)
            err_text = "\n".join(stderr_lines).strip()
            if not err_text and proc.stderr:
                try:
                    read_val = proc.stderr.read()
                    if isinstance(read_val, str) and read_val.strip():
                        err_text = read_val.strip()
                except Exception:
                    pass
            try:
                if proc.stderr and hasattr(proc.stderr, "close"):
                    proc.stderr.close()
            except Exception:
                pass
            msg = f"Ошибка запуска scrcpy (код {exit_code}): {err_text or 'Процесс завершился сразу после старта'}"
            return False, msg

        session = ScrcpySession(
            serial=serial,
            process=proc,
            start_time=time.time(),
            window_title=window_title,
            stderr_lines=stderr_lines,
            reader_thread=reader_thread,
        )

        was_cancelled = False
        with self._lock:
            self._in_flight.pop(serial, None)
            if self._stopping or serial in self._cancelled:
                self._cancelled.discard(serial)
                was_cancelled = True
            else:
                self._sessions[serial] = session

        if was_cancelled:
            try:
                proc.terminate()
                proc.wait(timeout=0.5)
            except Exception:
                try:
                    proc.kill()
                except Exception:
                    pass
            self._cleanup_session(session)
            return False, "Запуск scrcpy был отменен."

        return True, None

    def _cleanup_session(self, session: ScrcpySession) -> None:
        """Закрывает дескриптор stderr и фиксирует last_error для завершенной сессии."""
        if not session.is_running() and session.release_input is not None:
            session.release_input()

        if session.reader_thread and session.reader_thread.is_alive():
            session.reader_thread.join(timeout=0.2)

        try:
            if session.process.stderr and hasattr(session.process.stderr, "close"):
                session.process.stderr.close()
        except Exception:
            pass

        if session.last_error is None:
            if session.exit_code not in (None, 0):
                err = "\n".join(session.stderr_lines).strip()
                if not err and session.process.stderr:
                    try:
                        read_val = session.process.stderr.read()
                        if isinstance(read_val, str) and read_val.strip():
                            err = read_val.strip()
                    except Exception:
                        pass
                session.last_error = err or f"Процесс завершился с кодом {session.exit_code}"
            else:
                session.last_error = ""

    def stop(self, serial: str) -> tuple[bool, str | None]:
        """Останавливает окно scrcpy для указанного устройства."""
        with self._lock:
            in_flight = serial in self._in_flight
            proc = self._in_flight.get(serial)
            session = self._sessions.get(serial)

            # Отменяем только живые запросы; не оставляем sticky-флагов для несуществующих или закрытых окон
            if not in_flight and not (session and session.is_running()):
                if not session:
                    return False, f"Сессия scrcpy для '{serial}' не найдена."

            if in_flight:
                self._cancelled.add(serial)
                if proc is not None:
                    try:
                        proc.terminate()
                    except Exception:
                        pass
                if not (session and session.is_running()):
                    return True, None

        if not session:
            return True, None

        if not session.is_running():
            self._cleanup_session(session)
            return True, None

        try:
            # Сначала мягкая остановка SIGTERM
            session.process.terminate()
            try:
                session.process.wait(timeout=1.5)
            except subprocess.TimeoutExpired:
                # Если не завершился вовремя — принудительно SIGKILL
                session.process.kill()
                session.process.wait(timeout=1.0)
            self._cleanup_session(session)
            return True, None
        except Exception as exc:
            self._cleanup_session(session)
            return False, f"Ошибка при остановке scrcpy: {exc}"

    def stop_all(self) -> int:
        """Завершает все запущенные процессы scrcpy. Возвращает количество остановленных."""
        with self._lock:
            self._stopping = True
            for serial, proc in list(self._in_flight.items()):
                self._cancelled.add(serial)
                if proc is not None:
                    try:
                        proc.terminate()
                    except Exception:
                        pass
            sessions = list(self._sessions.values())

        stopped = 0
        for session in sessions:
            if session.is_running():
                try:
                    session.process.terminate()
                    stopped += 1
                except Exception:
                    pass

        # Ожидание завершения и очистка ресурсов
        for session in sessions:
            if session.is_running():
                try:
                    session.process.wait(timeout=0.5)
                except subprocess.TimeoutExpired:
                    try:
                        session.process.kill()
                    except Exception:
                        pass
                except Exception:
                    pass
            self._cleanup_session(session)

        with self._lock:
            self._stopping = False

        return stopped

    def poll_sessions(self) -> dict[str, bool]:
        """Опрашивает состояние всех процессов и возвращает статус активности."""
        with self._lock:
            sessions = list(self._sessions.items())

        status: dict[str, bool] = {}
        for serial, session in sessions:
            running = session.is_running()
            status[serial] = running
            if not running and session.last_error is None:
                self._cleanup_session(session)
        return status

    def handle_device_disconnection(self, current_connected_serials: set[str]) -> list[str]:
        """Обрабатывает отключение физических устройств от USB.

        Если устройство отключено, но его окно scrcpy еще числилось запущенным,
        аккуратно завершает процесс и возвращает список таких отключенных серийных номеров.
        """
        with self._lock:
            for serial, proc in list(self._in_flight.items()):
                if serial not in current_connected_serials:
                    self._cancelled.add(serial)
                    if proc is not None:
                        try:
                            proc.terminate()
                        except Exception:
                            pass
            sessions = list(self._sessions.items())

        disconnected_with_sessions: list[str] = []
        for serial, session in sessions:
            if serial not in current_connected_serials:
                if session.is_running():
                    logger.info("Устройство %s отключено, закрываем процесс scrcpy", serial)
                    self.stop(serial)
                    disconnected_with_sessions.append(serial)
        return disconnected_with_sessions
