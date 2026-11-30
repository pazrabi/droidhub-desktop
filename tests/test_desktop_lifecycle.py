"""Тесты жизненного цикла процессов scrcpy, отсутствия дублей и безопасного закрытия."""

from __future__ import annotations

import subprocess
import time
from unittest.mock import MagicMock, patch

import pytest

from desktop.scrcpy_manager import ScrcpyManager, ScrcpySession


@pytest.fixture(autouse=True)
def isolate_input_locks(tmp_path, monkeypatch):
    monkeypatch.setattr("desktop.device_input.get_default_storage_dir", lambda: tmp_path)


def test_scrcpy_session_is_running():
    """Проверка метода is_running для сессии scrcpy."""
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None  # Процесс активен
    session = ScrcpySession(
        serial="USB123",
        process=mock_proc,
        start_time=time.time(),
        window_title="DroidHub: Test",
    )
    assert session.is_running() is True
    assert session.exit_code is None

    mock_proc.poll.return_value = 0  # Процесс завершился
    assert session.is_running() is False
    assert session.exit_code == 0


def test_scrcpy_manager_start_success():
    """Проверка успешного запуска scrcpy: аргументы списком, явный -s, shell=False."""
    manager = ScrcpyManager("/mock/scrcpy", "/mock/adb")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None  # Успешно работает

    with patch("subprocess.Popen", return_value=mock_proc) as mock_popen:
        with patch("time.sleep"):  # Не ждем в тесте
            ok, err = manager.start("RFCT999", title="Pixel 8")
            assert ok is True
            assert err is None
            assert manager.is_running("RFCT999") is True

            # Проверяем параметры вызова Popen
            mock_popen.assert_called_once()
            args, kwargs = mock_popen.call_args
            cmd = args[0]
            assert cmd[0] == "/mock/scrcpy"
            assert "-s" in cmd
            assert cmd[cmd.index("-s") + 1] == "RFCT999"
            assert "--window-title=DroidHub: Pixel 8" in cmd
            assert "--max-size=720" in cmd
            assert "--no-audio" in cmd
            assert kwargs.get("shell") is False
            assert kwargs.get("encoding") == "utf-8"
            assert kwargs.get("errors") == "replace"
            assert kwargs["env"]["ADB"] == "/mock/adb"


def test_scrcpy_manager_prevent_duplicate_launch():
    """Проверка защиты от повторного запуска scrcpy для одного и того же устройства."""
    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None

    with patch("subprocess.Popen", return_value=mock_proc) as mock_popen:
        with patch("time.sleep"):
            # Первый запуск успешен
            ok1, _ = manager.start("RFCT999")
            assert ok1 is True
            assert mock_popen.call_count == 1

            # Второй запуск для того же серийника должен быть отклонен без вызова Popen!
            ok2, err2 = manager.start("RFCT999")
            assert ok2 is False
            assert "уже запущено" in (err2 or "")
            assert mock_popen.call_count == 1  # Больше Popen не вызывался!


def test_scrcpy_manager_immediate_crash_handling():
    """Проверка обработки немедленного падения scrcpy при старте."""
    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = 1  # Упал с кодом 1
    mock_proc.stderr = MagicMock()
    mock_proc.stderr.read.return_value = "ERROR: Could not open display"

    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep"):
            ok, err = manager.start("RFCT999")
            assert ok is False
            assert "Could not open display" in (err or "")
            assert manager.is_running("RFCT999") is False


def test_scrcpy_manager_file_not_found():
    """Проверка ошибки отсутствия исполняемого файла scrcpy."""
    manager = ScrcpyManager("/non/existent/scrcpy")
    with patch("subprocess.Popen", side_effect=FileNotFoundError):
        ok, err = manager.start("RFCT999")
        assert ok is False
        assert "не найден по пути" in (err or "")


def test_scrcpy_manager_stop_graceful_and_force():
    """Проверка мягкой остановки SIGTERM и принудительного SIGKILL при задержке."""
    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None

    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep"):
            manager.start("DEV1")

    # Сценарий 1: завершается штатно после terminate
    mock_proc.wait.return_value = 0
    ok, err = manager.stop("DEV1")
    assert ok is True
    mock_proc.terminate.assert_called_once()
    mock_proc.kill.assert_not_called()

    # Сценарий 2: таймаут на wait -> вызывается kill()
    mock_proc.reset_mock()
    mock_proc.poll.return_value = None
    mock_proc.wait.side_effect = [subprocess.TimeoutExpired(cmd=["scrcpy"], timeout=1.5), 0]
    ok, err = manager.stop("DEV1")
    assert ok is True
    mock_proc.terminate.assert_called_once()
    mock_proc.kill.assert_called_once()


def test_scrcpy_manager_stop_all():
    """Проверка закрытия всех открытых процессов."""
    manager = ScrcpyManager("/mock/scrcpy")
    mock1 = MagicMock()
    mock1.poll.return_value = None
    mock2 = MagicMock()
    mock2.poll.return_value = None

    with patch("subprocess.Popen", side_effect=[mock1, mock2]):
        with patch("time.sleep"):
            manager.start("DEV1")
            manager.start("DEV2")

    stopped = manager.stop_all()
    assert stopped == 2
    mock1.terminate.assert_called_once()
    mock2.terminate.assert_called_once()


def test_scrcpy_manager_handle_device_disconnection():
    """Проверка завершения scrcpy при физическом отключении устройства от USB."""
    manager = ScrcpyManager("/mock/scrcpy")
    mock1 = MagicMock()
    mock1.poll.return_value = None
    mock2 = MagicMock()
    mock2.poll.return_value = None

    with patch("subprocess.Popen", side_effect=[mock1, mock2]):
        with patch("time.sleep"):
            manager.start("USB_REMAINS")
            manager.start("USB_DISCONNECTED")

    # Теперь в подключенных остался только USB_REMAINS
    active_now = {"USB_REMAINS"}
    disconnected = manager.handle_device_disconnection(active_now)

    assert "USB_DISCONNECTED" in disconnected
    mock2.terminate.assert_called_once()
    # Для оставшегося terminate не вызывался
    mock1.terminate.assert_not_called()


def test_scrcpy_manager_background_stderr_drain():
    """Проверка фонового чтения stderr в отдельном daemon-потоке без deadlock (issue #1)."""
    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None
    # Эмулируем построчный поток вывода в stderr
    mock_proc.stderr = ["WARN: frame dropped\n", "INFO: connected\n"]

    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep"):
            ok, err = manager.start("DEV_DRAIN")
            assert ok is True
            session = manager.get_session("DEV_DRAIN")
            assert session is not None
            assert session.reader_thread is not None
            assert session.reader_thread.is_alive() is False  # список завершился быстро
            assert "WARN: frame dropped" in session.stderr_lines
            assert "INFO: connected" in session.stderr_lines


def test_scrcpy_manager_poll_sessions_cleanup_fd_and_no_reread():
    """Проверка закрытия stderr и защиты от повторных чтений завершенных процессов (issue #2)."""
    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None  # Изначально запущен
    mock_stderr = MagicMock()
    mock_proc.stderr = mock_stderr

    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep"):
            manager.start("DEV_POLL")

    session = manager.get_session("DEV_POLL")
    assert session is not None

    # До завершения процесса и первого poll дескриптор не закрывается reader-потоком (_drain_stderr)
    if session.reader_thread and session.reader_thread.is_alive():
        session.reader_thread.join(timeout=0.5)
    mock_stderr.close.assert_not_called()

    # Теперь процесс завершился штатно (код 0)
    mock_proc.poll.return_value = 0

    # Первый опрос: должен закрыть дескриптор и зафиксировать last_error = ""
    status1 = manager.poll_sessions()
    assert status1["DEV_POLL"] is False
    assert session.last_error == ""
    mock_stderr.close.assert_called_once()

    # Сбрасываем счетчик вызовов
    mock_stderr.reset_mock()

    # Второй опрос: повторных чтений или закрытий происходить НЕ должно!
    status2 = manager.poll_sessions()
    assert status2["DEV_POLL"] is False
    mock_stderr.read.assert_not_called()
    mock_stderr.close.assert_not_called()


def test_scrcpy_manager_race_launch_and_stop():
    """Проверка отмены in-flight запуска при вызове stop(): процесс завершается и не сохраняется."""
    import threading

    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None

    sleep_started = threading.Event()
    allow_sleep_finish = threading.Event()

    def fake_sleep(duration):
        sleep_started.set()
        allow_sleep_finish.wait(timeout=2.0)

    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep", side_effect=fake_sleep):
            result = []

            def run_start():
                ok, err = manager.start("RACE_DEV")
                result.append((ok, err))

            thread = threading.Thread(target=run_start)
            thread.start()

            # Ждем, пока запуск дойдет до time.sleep (процесс уже в in_flight)
            assert sleep_started.wait(timeout=1.0)
            assert "RACE_DEV" in manager._in_flight

            # Пользователь нажимает "Stop"
            ok_stop, _ = manager.stop("RACE_DEV")
            assert ok_stop is True
            mock_proc.terminate.assert_called()

            # Разрешаем завершиться sleep
            allow_sleep_finish.set()
            thread.join(timeout=1.0)

            assert len(result) == 1
            ok_launch, err_launch = result[0]
            assert ok_launch is False
            assert "отменен" in (err_launch or "").lower()

            # В сессиях менеджера устройство НЕ должно остаться!
            assert manager.get_session("RACE_DEV") is None
            assert manager.is_running("RACE_DEV") is False


def test_scrcpy_manager_race_launch_and_stop_all():
    """Проверка отмены in-flight запуска при вызове stop_all()."""
    import threading

    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None

    sleep_started = threading.Event()
    allow_sleep_finish = threading.Event()

    def fake_sleep(duration):
        sleep_started.set()
        allow_sleep_finish.wait(timeout=2.0)

    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep", side_effect=fake_sleep):
            result = []
            thread = threading.Thread(target=lambda: result.append(manager.start("DEV_ALL")))
            thread.start()

            assert sleep_started.wait(timeout=1.0)
            manager.stop_all()
            mock_proc.terminate.assert_called()

            allow_sleep_finish.set()
            thread.join(timeout=1.0)

            assert len(result) == 1
            ok, err = result[0]
            assert ok is False
            assert manager.get_session("DEV_ALL") is None


def test_scrcpy_manager_race_launch_and_disconnect():
    """Проверка отключения устройства во время in-flight запуска: процесс завершается и не утекает."""
    import threading

    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None

    sleep_started = threading.Event()
    allow_sleep_finish = threading.Event()

    def fake_sleep(duration):
        sleep_started.set()
        allow_sleep_finish.wait(timeout=2.0)

    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep", side_effect=fake_sleep):
            result = []
            thread = threading.Thread(target=lambda: result.append(manager.start("DEV_DISC")))
            thread.start()

            assert sleep_started.wait(timeout=1.0)
            # Отключение устройства: список подключенных пуст
            manager.handle_device_disconnection(set())
            mock_proc.terminate.assert_called()

            allow_sleep_finish.set()
            thread.join(timeout=1.0)

            assert len(result) == 1
            assert result[0][0] is False
            assert manager.get_session("DEV_DISC") is None


def test_scrcpy_manager_enumeration_does_not_block_during_launch():
    """Проверка: чтение состояния менеджера (is_running, poll_sessions) не блокируется засыпающим запуском."""
    import threading

    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None

    sleep_started = threading.Event()
    allow_sleep_finish = threading.Event()

    def slow_sleep(duration):
        sleep_started.set()
        allow_sleep_finish.wait(timeout=2.0)

    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep", side_effect=slow_sleep):
            thread = threading.Thread(target=lambda: manager.start("SLOW_DEV"))
            thread.start()

            assert sleep_started.wait(timeout=1.0)

            # Вызовы чтения не должны блокироваться на slow_sleep
            start_t = time.time()
            assert manager.is_running("OTHER_DEV") is False
            assert manager.get_active_serials() == set()
            assert manager.poll_sessions() == {}
            elapsed = time.time() - start_t
            assert elapsed < 0.2  # Мгновенно!

            allow_sleep_finish.set()
            thread.join(timeout=1.0)


def test_scrcpy_manager_start_cancelled_before_popen():
    """Проверка отмены до вызова start(): subprocess.Popen не вызывается (issue #3)."""
    manager = ScrcpyManager("/mock/scrcpy")
    manager._cancelled.add("PRE_CANCEL")
    with patch("subprocess.Popen") as mock_popen:
        ok, err = manager.start("PRE_CANCEL")
        assert ok is False
        assert "отменен" in (err or "").lower()
        mock_popen.assert_not_called()
        assert "PRE_CANCEL" not in manager._cancelled


def test_scrcpy_manager_in_flight_state_and_deduplication():
    """Проверка доступности процесса и дедупликации во время in-flight фазы (issue #2)."""
    import threading

    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None

    sleep_started = threading.Event()
    allow_sleep_finish = threading.Event()

    def fake_sleep(duration):
        sleep_started.set()
        allow_sleep_finish.wait(timeout=2.0)

    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep", side_effect=fake_sleep):
            thread = threading.Thread(target=lambda: manager.start("IN_FLIGHT_DEV"))
            thread.start()

            assert sleep_started.wait(timeout=1.0)
            assert "IN_FLIGHT_DEV" in manager._in_flight

            # Во время in-flight: is_running возвращает True
            assert manager.is_running("IN_FLIGHT_DEV") is True

            # Повторный вызов start предотвращается дедупликацией
            ok_dup, err_dup = manager.start("IN_FLIGHT_DEV")
            assert ok_dup is False
            assert "уже запущено" in (err_dup or "").lower()

            allow_sleep_finish.set()
            thread.join(timeout=1.0)

            # После успешного перехода в сессию:
            assert "IN_FLIGHT_DEV" not in manager._in_flight
            assert manager.is_running("IN_FLIGHT_DEV") is True
            assert manager.get_session("IN_FLIGHT_DEV") is not None


def test_scrcpy_manager_reopen_after_ordinary_close_succeeds_first_retry():
    """Регрессионный тест: после штатного закрытия окно открывается снова с первой попытки."""
    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc1 = MagicMock()
    mock_proc1.poll.return_value = None
    mock_proc1.wait.return_value = 0
    mock_proc1.terminate.side_effect = lambda: setattr(mock_proc1, "poll", MagicMock(return_value=0))

    with patch("subprocess.Popen", return_value=mock_proc1):
        with patch("time.sleep"):
            ok1, err1 = manager.start("REOPEN_DEV")
            assert ok1 is True
            assert err1 is None

    assert manager.is_running("REOPEN_DEV") is True
    assert "REOPEN_DEV" not in manager._cancelled

    # Штатная остановка активной сессии
    ok_stop, err_stop = manager.stop("REOPEN_DEV")
    assert ok_stop is True
    assert err_stop is None
    assert manager.is_running("REOPEN_DEV") is False
    assert "REOPEN_DEV" not in manager._cancelled  # Нет sticky-флага!

    # Первая же попытка повторного открытия должна завершиться успехом!
    mock_proc2 = MagicMock()
    mock_proc2.poll.return_value = None

    with patch("subprocess.Popen", return_value=mock_proc2):
        with patch("time.sleep"):
            ok2, err2 = manager.start("REOPEN_DEV")
            assert ok2 is True
            assert err2 is None

    assert manager.is_running("REOPEN_DEV") is True
    assert manager.get_session("REOPEN_DEV") is not None


def test_scrcpy_manager_stop_nonexistent_or_closed_leaves_no_sticky_flag():
    """Регрессионный тест: остановка несуществующего или уже закрытого окна не оставляет sticky-флагов."""
    manager = ScrcpyManager("/mock/scrcpy")

    # 1. Остановка несуществующего устройства
    ok_stop, err_stop = manager.stop("NONEXISTENT_DEV")
    assert ok_stop is False
    assert "не найдена" in (err_stop or "").lower()
    assert "NONEXISTENT_DEV" not in manager._cancelled

    # Первый запуск этого устройства успешен с первой попытки
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None
    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep"):
            ok_start, err_start = manager.start("NONEXISTENT_DEV")
            assert ok_start is True
            assert err_start is None

    # Имитируем, что процесс завершился сам (окно закрылось пользователем)
    mock_proc.poll.return_value = 0
    assert manager.is_running("NONEXISTENT_DEV") is False

    # 2. Остановка уже закрытого окна не добавляет флаг отмены
    ok_stop2, err_stop2 = manager.stop("NONEXISTENT_DEV")
    assert ok_stop2 is True
    assert "NONEXISTENT_DEV" not in manager._cancelled

    # Следующий запуск успешен с первой попытки
    mock_proc3 = MagicMock()
    mock_proc3.poll.return_value = None
    with patch("subprocess.Popen", return_value=mock_proc3):
        with patch("time.sleep"):
            ok3, err3 = manager.start("NONEXISTENT_DEV")
            assert ok3 is True
            assert err3 is None


def test_scrcpy_manager_cancellation_stops_overlapped_start_before_and_during_popen():
    """Регрессионный тест: отмена останавливает перекрывающийся start до/во время Popen."""
    import threading

    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None

    popen_called = threading.Event()
    allow_popen = threading.Event()

    def blocking_popen(*args, **kwargs):
        popen_called.set()
        allow_popen.wait(timeout=2.0)
        return mock_proc

    result = []
    with patch("subprocess.Popen", side_effect=blocking_popen):
        with patch("time.sleep"):
            thread = threading.Thread(target=lambda: result.append(manager.start("OVERLAP_DEV")))
            thread.start()

            # Ждем входа в Popen: устройство уже в in-flight
            assert popen_called.wait(timeout=1.0)
            assert "OVERLAP_DEV" in manager._in_flight

            # Параллельный stop
            ok_stop, _ = manager.stop("OVERLAP_DEV")
            assert ok_stop is True

            allow_popen.set()
            thread.join(timeout=1.0)

    assert len(result) == 1
    ok_launch, err_launch = result[0]
    assert ok_launch is False
    assert "отменен" in (err_launch or "").lower()
    assert manager.get_session("OVERLAP_DEV") is None
    assert "OVERLAP_DEV" not in manager._cancelled  # Очищено, не sticky!

    # Следующая попытка открывается штатно с первой попытки
    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep"):
            ok_retry, err_retry = manager.start("OVERLAP_DEV")
            assert ok_retry is True
            assert err_retry is None


def test_scrcpy_manager_is_running_reads_atomic_and_nonblocking_while_cancelled_process_waits():
    """Регрессионный тест: чтение is_running атомарно и не блокируется замком менеджера во время ожидания завершения отмененного процесса."""
    import threading

    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = None

    wait_entered = threading.Event()
    allow_wait_finish = threading.Event()

    def slow_wait(*args, **kwargs):
        wait_entered.set()
        allow_wait_finish.wait(timeout=2.0)
        return 0

    mock_proc.wait = MagicMock(side_effect=slow_wait)

    sleep_started = threading.Event()
    allow_sleep_finish = threading.Event()

    def fake_sleep(duration):
        sleep_started.set()
        allow_sleep_finish.wait(timeout=2.0)

    with patch("subprocess.Popen", return_value=mock_proc):
        with patch("time.sleep", side_effect=fake_sleep):
            result = []
            thread = threading.Thread(target=lambda: result.append(manager.start("WAIT_DEV")))
            thread.start()

            assert sleep_started.wait(timeout=1.0)

            # Вызываем stop()
            ok_stop, _ = manager.stop("WAIT_DEV")
            assert ok_stop is True

            # Разрешаем sleep завершиться -> start переходит в ветку отмены и вызывает proc.wait()
            allow_sleep_finish.set()
            assert wait_entered.wait(timeout=1.0)

            # В этот момент процесс отменен и ждет в proc.wait() БЕЗ удержания lock
            t0 = time.time()
            # is_running должен сразу возвращать False, не блокируясь
            assert manager.is_running("WAIT_DEV") is False
            assert manager.is_running("OTHER_DEV") is False
            assert "WAIT_DEV" not in manager._in_flight  # Атомарно удалено из in_flight под lock
            elapsed = time.time() - t0
            assert elapsed < 0.2  # Мгновенно!

            allow_wait_finish.set()
            thread.join(timeout=1.0)

    assert len(result) == 1
    assert result[0][0] is False
    assert "отменен" in (result[0][1] or "").lower()


def test_scrcpy_manager_stop_closed_session_does_not_hold_lock_during_cleanup():
    """Регрессионный тест: остановка закрытой сессии вызывает _cleanup_session без удержания manager lock."""
    manager = ScrcpyManager("/mock/scrcpy")
    mock_proc = MagicMock()
    mock_proc.poll.return_value = 0  # Процесс уже завершен
    session = ScrcpySession(
        serial="CLOSED_DEV",
        process=mock_proc,
        start_time=time.time(),
        window_title="test",
    )
    manager._sessions["CLOSED_DEV"] = session

    was_locked_during_cleanup = []
    original_cleanup = manager._cleanup_session

    def spy_cleanup(sess):
        was_locked_during_cleanup.append(manager._lock.locked())
        original_cleanup(sess)

    with patch.object(manager, "_cleanup_session", side_effect=spy_cleanup):
        ok, err = manager.stop("CLOSED_DEV")
        assert ok is True
        assert err is None
        assert was_locked_during_cleanup == [False]


def test_scrcpy_manager_is_running_with_old_closed_session_and_new_in_flight():
    """Регрессионный тест: is_running учитывает in-flight при наличии старой неактивной сессии и проверяет cancelled."""
    manager = ScrcpyManager("/mock/scrcpy")
    mock_old_proc = MagicMock()
    mock_old_proc.poll.return_value = 0  # завершен
    old_session = ScrcpySession(
        serial="REUSE_DEV",
        process=mock_old_proc,
        start_time=time.time(),
        window_title="old",
    )
    manager._sessions["REUSE_DEV"] = old_session

    # Старая сессия не активна
    assert manager.is_running("REUSE_DEV") is False

    # Новый запуск в in_flight с работающим процессом
    mock_new_proc = MagicMock()
    mock_new_proc.poll.return_value = None  # работает
    manager._in_flight["REUSE_DEV"] = mock_new_proc

    # is_running должен вернуть True
    assert manager.is_running("REUSE_DEV") is True

    # Если запрос отменен, is_running должен вернуть False
    manager._cancelled.add("REUSE_DEV")
    assert manager.is_running("REUSE_DEV") is False
