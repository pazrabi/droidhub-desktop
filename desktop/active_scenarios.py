"""Join live USB executions and durable plans for the Scripts landing page."""

from dataclasses import dataclass
from datetime import date, datetime
import json
from pathlib import Path

from desktop.autonomy_config import AutonomyConfig
from desktop.file_lock import ReadinessBusyError, claim_file_lock
from desktop.google_warmup import GoogleWarmupPlanStore, WarmupPlanStoreError
from desktop.run_history import list_scenario_activity
from desktop.scenario_worker import reconcile_scenario_activity


@dataclass(frozen=True)
class ActiveScenario:
    key: str
    scenario: str
    status: str
    devices: tuple[str, ...]
    created_at: int | None = None
    run_id: str | None = None
    completed_days: int | None = None
    target_days: int | None = None
    targets_finished: int | None = None
    last_session_at: str = ''
    schedule_period: str = ''
    schedule_note: str = ''
    account_entry_id: str | None = None
    next_session_at: str = ''
    paused: bool = False
    auto_continue: bool = True


@dataclass(frozen=True)
class ScenarioActivity:
    rows: tuple[ActiveScenario, ...]
    warning: str = ''


def _read_schedules(directory: Path, today: date | None):
    try:
        config = AutonomyConfig.load(directory / 'autonomy.json')
    except FileNotFoundError:
        return [], {}, ''
    except (OSError, KeyError, TypeError, ValueError):
        return [], {}, 'Не удалось прочитать расписания сценариев.'
    runs = {}
    daemon_running = False
    try:
        with claim_file_lock(directory / 'autonomy.lock', create=False):
            pass
    except FileNotFoundError:
        pass
    except ReadinessBusyError:
        daemon_running = True
    except OSError:
        return [], {}, 'Не удалось проверить запуск планировщика.'
    try:
        state = json.loads((directory / 'autonomy-state.json').read_text(encoding='utf-8'))
        runs = {job_id: item['run_id'] for job_id, item in state.get('jobs', {}).items() if item.get('run_id')}
    except FileNotFoundError:
        pass
    except (OSError, ValueError, TypeError, KeyError, AttributeError):
        return [], {}, 'Не удалось прочитать состояние расписаний.'
    current = today or datetime.now(config.zone).date()
    schedules = []
    for job in config.schedules:
        if job.end_date is not None and job.end_date < current:
            continue
        upcoming = job.start_date is not None and current < job.start_date
        status = 'scheduled_future' if upcoming else 'scheduled' if daemon_running else 'scheduler_off'
        period = f'До {job.end_date:%d.%m.%Y}' if job.end_date else 'Без даты окончания'
        note = f'{job.id} · с {job.start_date:%d.%m.%Y}' if job.start_date else job.id
        schedules.append((job, status, period, note))
    return schedules, runs, ''


def load_activity(path: Path, *, today: date | None = None) -> ScenarioActivity:
    warning = ''
    try:
        plans = GoogleWarmupPlanStore(path.with_name('google_warmup_plans.json')).unfinished()
    except WarmupPlanStoreError as exc:
        plans = []
        warning = str(exc)
    plan_accounts = {row['account_entry_id'] for row in plans}
    active, latest = list_scenario_activity(path, plan_accounts=plan_accounts)
    if active and reconcile_scenario_activity(path):
        active, latest = list_scenario_activity(path, plan_accounts=plan_accounts)
    live_by_plan = {}
    for run in active:
        if run['scenario'] == 'google_warmup' and len(run['devices']) == 1:
            plan_key = run['account_entry_id'], run['devices'][0]
            previous = live_by_plan.get(plan_key)
            if previous is None or (previous['status'] != 'running' and run['status'] == 'running'):
                live_by_plan[plan_key] = run

    current_date = (today or date.today()).isoformat()
    rows, included = [], set()
    for plan in plans:
        account, device = plan['account_entry_id'], plan['device_id']
        run = live_by_plan.get((account, device))
        recent = run or latest.get((account, device))
        status = 'waiting'
        if run:
            status = run['status']
            included.add(run['run_id'])
        elif plan.get('paused'):
            status = 'paused'
        elif recent and recent['status'] in {'failed', 'partial'} and recent['code'] != 'WARMUP_DAY_COOLDOWN':
            status = 'attention'
        elif plan.get('last_session_date') == current_date:
            status = 'waiting_day'
        rows.append(ActiveScenario(
            key=f'plan:{account}', scenario='google_warmup', status=status, devices=(device,),
            created_at=recent['created_at'] if recent else None, run_id=recent['run_id'] if recent else None,
            completed_days=plan['completed_days'], target_days=plan['target_days'],
            last_session_at=plan.get('last_session_at') or '',
            account_entry_id=account,
            next_session_at=plan.get('next_session_at') or '',
            paused=bool(plan.get('paused', False)),
            auto_continue=bool(plan.get('auto_continue', True)),
        ))
    schedules, scheduled_runs, schedule_warning = _read_schedules(path.parent, today)
    activity_by_id = {run['run_id']: run for run in active}
    for job, status, period, note in schedules:
        run = activity_by_id.get(scheduled_runs.get(job.id))
        if run and (run['scenario'] != job.scenario or run['devices'] != (job.serial,)):
            run = None
        if run:
            status = run['status']
            included.add(run['run_id'])
        rows.append(ActiveScenario(
            key=f'schedule:{job.id}', scenario=job.scenario, status=status, devices=(job.serial,),
            created_at=run['created_at'] if run else None, run_id=run['run_id'] if run else None,
            schedule_period=period, schedule_note=note,
        ))
    rows.extend(ActiveScenario(
        key=f"run:{run['run_id']}", scenario=run['scenario'], status=run['status'],
        devices=run['devices'], created_at=run['created_at'], run_id=run['run_id'],
        targets_finished=run['targets_finished'],
    ) for run in active if run['run_id'] not in included)
    priority = {'running': 0, 'queued': 1, 'attention': 2, 'waiting': 3, 'waiting_day': 4,
                'paused': 5, 'scheduled': 6, 'scheduled_future': 7, 'scheduler_off': 8}
    rows.sort(key=lambda row: (priority[row.status], -(row.created_at or 0), row.key))
    return ScenarioActivity(tuple(rows), ' '.join(filter(None, (warning, schedule_warning))))
