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


def test_paused_warmup_plan_exposes_pause_and_auto_schedule_fields(tmp_path):
    journal = tmp_path / 'script-runs.sqlite3'
    account = 'f' * 32
    (tmp_path / 'google_warmup_plans.json').write_text(json.dumps({account: {
        'device_id': 'A', 'status': 'active', 'paused': True, 'auto_continue': True,
        'next_session_at': '2026-12-08T10:00:00+00:00',
        'completed_days': 3, 'target_days': 14,
    }}))
    row, = load_activity(journal).rows
    assert row.status == 'paused'
    assert row.paused is True
    assert row.auto_continue is True
    assert row.account_entry_id == account
    assert row.next_session_at == '2026-12-08T10:00:00+00:00'


def test_active_scenarios_view_plan_controls_and_status_details():
    import tkinter as tk
    from desktop.active_scenarios import ActiveScenario, ScenarioActivity
    from desktop.active_scenarios_view import ActiveScenariosView

    try:
        root = tk.Tk()
    except tk.TclError:
        return
    root.withdraw()
    try:
        calls = []
        view = ActiveScenariosView(
            root,
            on_open=lambda rid: calls.append(('open', rid)),
            on_catalog=lambda: None,
            on_refresh=lambda: None,
            on_run_plan_now=lambda acc, row: calls.append(('run', acc, row.status)),
            on_toggle_plan_pause=lambda acc, row: calls.append(('pause', acc, row.paused)),
            on_cancel_plan=lambda acc, row: calls.append(('cancel', acc)),
        )
        row = ActiveScenario(
            key='plan:' + 'f' * 32,
            scenario='google_warmup',
            status='waiting_day',
            devices=('DEV1',),
            run_id='run-1',
            completed_days=3,
            target_days=14,
            last_session_at='2026-12-07T08:30:00+00:00',
            account_entry_id='f' * 32,
            next_session_at='2026-12-08T10:00:00+00:00',
            paused=False,
            auto_continue=True,
        )
        view.set_activity(ScenarioActivity(rows=(row,)), {'DEV1': 'Pixel 8'})
        view.tree.selection_set(row.key)
        view._sync_selection()
        details = view._details.cget('text')
        assert 'Следующий сеанс авто' in details
        due_row = ActiveScenario(
            key='plan:' + 'f' * 32,
            scenario='google_warmup',
            status='waiting_day',
            devices=('DEV1',),
            run_id='run-1',
            completed_days=3,
            target_days=14,
            last_session_at='2026-12-07T08:30:00+00:00',
            account_entry_id='f' * 32,
            next_session_at='2020-01-01T10:00:00+00:00',
            paused=False,
            auto_continue=True,
        )
        view.set_activity(
            ScenarioActivity(rows=(due_row,)),
            {'DEV1': 'Pixel 8'},
            {'DEV1': 'Подключите телефон по USB.'},
        )
        assert 'Автозапуск ждёт: Подключите телефон по USB.' in view._details.cget('text')
        view._run_now_btn.invoke()
        view._pause_btn.invoke()
        view._cancel_plan_btn.invoke()
        assert ('run', 'f' * 32, 'waiting_day') in calls
        assert ('pause', 'f' * 32, False) in calls
        assert ('cancel', 'f' * 32) in calls
    finally:
        root.destroy()
