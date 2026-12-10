from datetime import datetime
from types import SimpleNamespace
from unittest.mock import Mock
from zoneinfo import ZoneInfo

from desktop.autonomy import _advance_job
from desktop.autonomy_config import Schedule


def test_daily_schedule_with_overnight_window():
    job = Schedule.parse({'id': 'overnight', 'serial': 'A', 'at': ['00:05'], 'window': ['23:00', '01:00']})
    zone = ZoneInfo('Europe/Samara')
    assert job.slot(datetime(2026, 12, 7, 0, 5, tzinfo=zone), grace_seconds=180) == '2026-12-07-5'
    assert job.slot(datetime(2026, 12, 7, 1, 0, tzinfo=zone), grace_seconds=180) is None


def test_missing_previous_run_does_not_repeat_before_next_slot(monkeypatch, tmp_path):
    job = Schedule.parse({'id': 'maint', 'serial': 'A', 'every_seconds': 60})
    state = {'maint': {'slot': 'i1', 'run_id': 'missing'}}
    start = Mock(return_value='next-run')
    monkeypatch.setattr('desktop.autonomy.start_run', start)
    monkeypatch.setattr('desktop.autonomy.read_run', lambda *args: None)
    args = (set(), tmp_path / 'journal', '/test/adb')
    _advance_job(job, state, 'i1', *args, 75, window_open=True, persist=lambda: None)
    assert state['maint']['result'] == 'RUN_MISSING'
    assert state['maint']['done']
    start.assert_not_called()
    _advance_job(job, state, 'i2', *args, 120, window_open=True, persist=lambda: None)
    assert state['maint']['run_id'] == 'next-run'
    start.assert_called_once()


def test_scheduled_input_captures_fresh_usb_scope(monkeypatch, tmp_path):
    job = Schedule.parse({'id': 'write', 'serial': 'A', 'scenario': 'google_warmup',
                          'params': {'account_entry_id': 'a' * 32}, 'every_seconds': 60})
    state = {}
    start = Mock(return_value='run')
    monkeypatch.setattr('desktop.autonomy.start_run', start)
    instance_a, instance_b = 'a' * 64, 'b' * 64
    instance = Mock(side_effect=[instance_a, instance_b, instance_b, instance_b])
    probe = Mock()
    probe.check_transport.return_value = SimpleNamespace(transport_id='7')
    monkeypatch.setattr('desktop.autonomy.local_adb_server_instance', instance)
    monkeypatch.setattr('desktop.autonomy.USBReadinessProbe', lambda _adb: probe)
    args = (set(), tmp_path / 'journal', '/test/adb')
    _advance_job(job, state, 'i1', *args, 75, window_open=True, persist=lambda: None)
    start.assert_not_called()
    _advance_job(job, state, 'i1', *args, 105, window_open=True, persist=lambda: None)
    start.assert_called_once()
    assert start.call_args.kwargs['transport_ids'] == {'A': '7'}
    assert start.call_args.kwargs['execution_plan']['adb_server_instance'] == instance_b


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


def test_autonomy_tick_dispatches_due_google_warmup_plan(monkeypatch, tmp_path):
    import json
    from desktop.autonomy import _tick
    from desktop.autonomy_config import AutonomyConfig

    account = 'a' * 32
    plans_file = tmp_path / 'google_warmup_plans.json'
    plans_file.write_text(json.dumps({account: {
        'device_id': 'USB_1',
        'region': 'US',
        'target_days': 7,
        'completed_days': 1,
        'last_session_date': '2026-12-01',
        'next_session_at': '2026-12-02T09:00:00+00:00',
        'auto_continue': True,
        'paused': False,
        'status': 'active',
    }}))

    fake_probe = Mock()
    fake_probe.check_transport.return_value = SimpleNamespace(transport_id='t-11')
    monkeypatch.setattr('desktop.autonomy.USBReadinessProbe', lambda _adb: fake_probe)
    monkeypatch.setattr('desktop.autonomy.local_adb_server_instance', lambda timeout=2.0: 'inst-1')
    monkeypatch.setattr('desktop.autonomy.device_input_journal', lambda: SimpleNamespace(pending=lambda _s: None))
    dispatched = Mock(return_value=['run-warmup-day2'])
    monkeypatch.setattr('desktop.autonomy.dispatch_due_warmup_plans', dispatched)
    monkeypatch.setattr('desktop.autonomy.time', lambda: datetime(2026, 12, 7, 12, 0, tzinfo=ZoneInfo('UTC')).timestamp())

    config = AutonomyConfig(
        schedules=(), devices=(), zone=ZoneInfo('UTC'), poll_seconds=30,
        min_battery=15, max_temperature=45, check_hub=False, telegram=False,
    )
    state = {'alerts': [], 'jobs': {}}
    _tick(config, state, tmp_path / 'script-runs.sqlite3', '/test/adb', None, lambda: None)

    dispatched.assert_called_once()
    assert dispatched.call_args.kwargs['ready_devices'] == {'USB_1': ('t-11', 'inst-1')}

    dispatched.reset_mock()
    _tick(config, state, tmp_path / 'script-runs.sqlite3', '/test/adb', None, lambda: None,
          dispatch_saved_plans=False)
    dispatched.assert_not_called()

    monkeypatch.setattr('desktop.autonomy.local_adb_server_instance', lambda timeout=2.0: None)
    _tick(config, state, tmp_path / 'script-runs.sqlite3', '/test/adb', None, lambda: None)
    dispatched.assert_not_called()
