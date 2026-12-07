from datetime import date
import json
from uuid import uuid4

from desktop.active_scenarios import load_activity
from desktop.file_lock import claim_file_lock
from desktop.readiness_runtime import scenario_lease_path
from desktop.run_store import RunStore


def test_active_runs_and_latest_multiday_state_survive_fresh_reads(tmp_path):
    journal = tmp_path / 'script-runs.sqlite3'
    plans = tmp_path / 'google_warmup_plans.json'
    account = 'e' * 32
    plans.write_text(json.dumps({account: {
        'device_id': 'A', 'status': 'active', 'completed_days': 20, 'target_days': 365,
        'last_session_date': '2026-12-07', 'last_session_at': '2026-12-07T08:30:00+00:00',
    }}))
    worker = str(uuid4())
    with RunStore(str(journal)) as store:
        old = store.create_run(scenario='google_warmup', request_id='old', targets=['A'],
                               params={'account_entry_id': account})
        store.record_target(old, 'A', {'status': 'succeeded'})
        live = store.create_run(scenario='full_diagnostics', request_id='live', targets=['B'],
                                params={}, queued_worker_id=worker)
    with claim_file_lock(scenario_lease_path(journal, worker)):
        queued, waiting = load_activity(journal, today=date(2026, 12, 7)).rows
        assert (queued.run_id, queued.status) == (live, 'queued')
        assert (waiting.run_id, waiting.status, waiting.completed_days, waiting.target_days) == (old, 'waiting_day', 20, 365)
        assert load_activity(journal, today=date(2026, 12, 8)).rows[1].status == 'waiting'
    assert [item.run_id for item in load_activity(journal).rows] == [old]


def test_queued_day_and_parent_plan_share_one_row(tmp_path):
    journal = tmp_path / 'script-runs.sqlite3'
    account = 'e' * 32
    (tmp_path / 'google_warmup_plans.json').write_text(json.dumps({account: {
        'device_id': 'A', 'status': 'active', 'completed_days': 2, 'target_days': 20,
    }}))
    worker = str(uuid4())
    with RunStore(str(journal)) as store:
        run = store.create_run(scenario='google_warmup', request_id='today', targets=['A'],
                               params={'account_entry_id': account}, queued_worker_id=worker)
    with claim_file_lock(scenario_lease_path(journal, worker)):
        row, = load_activity(journal).rows
        assert row.status == 'queued'
        assert row.run_id == run and row.completed_days == 2


def test_open_ended_schedule_is_visible_with_an_honest_daemon_status(tmp_path):
    (tmp_path / 'autonomy.json').write_text(json.dumps({
        'schedules': [{'id': 'daily', 'serial': 'B', 'scenario': 'full_diagnostics', 'at': ['08:00']}],
    }))
    row, = load_activity(tmp_path / 'script-runs.sqlite3').rows
    assert row.schedule_period == 'Без даты окончания'
    assert row.status == 'scheduler_off'
    with claim_file_lock(tmp_path / 'autonomy.lock'):
        row, = load_activity(tmp_path / 'script-runs.sqlite3').rows
        assert row.status == 'scheduled'
