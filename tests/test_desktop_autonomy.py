from datetime import datetime
from unittest.mock import Mock
from zoneinfo import ZoneInfo

from desktop.autonomy import _advance_job
from desktop.autonomy_config import Schedule


def test_daily_schedule_with_overnight_window():
    job = Schedule.parse({'id': 'overnight', 'serial': 'A', 'at': ['00:05'], 'window': ['23:00', '01:00']})
    zone = ZoneInfo('Europe/Samara')
    assert job.slot(datetime(2026, 12, 7, 0, 5, tzinfo=zone), grace_seconds=180) == '2026-12-07-5'
    assert job.slot(datetime(2026, 12, 7, 1, 0, tzinfo=zone), grace_seconds=180) is None


def test_retry_is_bounded_and_stops_for_manual_reconciliation(monkeypatch, tmp_path):
    job = Schedule.parse({'id': 'maint', 'serial': 'A', 'every_seconds': 60, 'retries': 1})
    start = Mock(side_effect=['run-1', 'run-2'])
    monkeypatch.setattr('desktop.autonomy.start_run', start)
    monkeypatch.setattr('desktop.autonomy.read_run', lambda *args: {
        'status': 'failed', 'targets': [{'result': {'code': 'RUN_INTERRUPTED', 'safe_retry': True}}],
    })
    state = {}

    def advance(slot, now, issues=()):
        _advance_job(job, state, slot, set(issues), tmp_path / 'journal', '/test/adb', now,
                     window_open=True, persist=lambda: None)

    advance('i1', 60, ['INPUT_RECONCILE'])
    start.assert_not_called()
    advance('i1', 70)
    advance('i1', 80)
    advance('i1', 100)
    assert start.call_count == 1
    advance('i1', 112)
    advance('i1', 115)
    assert start.call_count == 2
    assert state['maint']['done']
    assert start.call_args_list[0].kwargs['request_id'] != start.call_args_list[1].kwargs['request_id']


def test_calendar_dates_bound_schedule_only_when_configured():
    zone = ZoneInfo('Europe/Samara')
    interval = {'id': 'calendar', 'serial': 'A', 'every_seconds': 60}
    bounded = Schedule.parse({**interval, 'start_date': '2026-12-07', 'end_date': '2027-12-07'})
    forever = Schedule.parse(interval)
    assert bounded.slot(datetime(2026, 12, 6, tzinfo=zone), grace_seconds=180) is None
    assert bounded.slot(datetime(2027, 12, 7, tzinfo=zone), grace_seconds=180)
    far_future = datetime(2099, 12, 8, tzinfo=zone)
    assert bounded.slot(far_future, grace_seconds=180) is None
    assert forever.slot(far_future, grace_seconds=180)
