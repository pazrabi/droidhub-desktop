"""Background scheduler and Watchdog for explicitly configured devices."""

from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from hashlib import sha256
import json
import logging
import os
from pathlib import Path
import sqlite3
from tempfile import NamedTemporaryFile
from time import sleep, time

from desktop.adb_server_instance import local_adb_server_instance
from desktop.autonomy_config import AutonomyConfig
from desktop.binaries import find_adb
from desktop.device_input import device_input_journal
from desktop.file_lock import claim_file_lock
from desktop.google_warmup import GoogleWarmupPlanStore, WarmupPlanStoreError, dispatch_due_warmup_plans
from desktop.hub_client import HubClientError
from desktop.hub_connection_settings import HubSettingsError
from desktop.input_journal import InputJournalError
from desktop.link_storage import get_default_storage_dir
from desktop.network_service import V2BOX_PACKAGE
from desktop.network_store import NetworkStore
from desktop.readiness_scenario import ProbeError, TIMEOUT
from desktop.readiness_usb_probe import USBReadinessProbe
from desktop.scenario_registry import SCENARIOS
from desktop.scenario_worker import read_run, start_run
from desktop.telegram_notifications import TelegramError, load_destination
from desktop.usb_proxy import validate_proxy_endpoint


_LOG = logging.getLogger(__name__)
_CRITICAL = {'INPUT_RECONCILE', 'INPUT_JOURNAL_UNAVAILABLE', 'ADB_UNAUTHORIZED', 'HUB_UNAVAILABLE',
             'USB_FLEET_DISCONNECTED', 'BATTERY_OVERHEAT'}
_STOPS = _CRITICAL | {'USB_DISCONNECTED', 'USB_SESSION_CHANGED', 'BATTERY_LOW', 'ADB_UNAVAILABLE'}
_NETWORK = {'NETWORK_UNAVAILABLE', 'V2BOX_INACTIVE', 'V2BOX_MISSING', 'PROXY_MISMATCH'}


def device_health(probe, serial: str, config: AutonomyConfig, networks: NetworkStore, journal) -> set[str]:
    issues = set()
    try:
        if journal.pending(serial) is not None:
            issues.add('INPUT_RECONCILE')
    except InputJournalError:
        issues.add('INPUT_JOURNAL_UNAVAILABLE')
    try:
        transport = probe.check_transport(serial, timeout=3).transport_id
        battery = probe.battery_details(serial, timeout=4, expected_transport_id=transport)
        temperature = battery['temperature_c']
        if battery['health'] == 'overheat' or (temperature is not None and temperature >= config.max_temperature):
            issues.add('BATTERY_OVERHEAT')
        if battery['level'] < config.min_battery and battery['charging'] is not True:
            issues.add('BATTERY_LOW')
        binding = networks.get_binding(serial)
        summary = probe.network_summary(serial, timeout=5, expected_transport_id=transport)
        if summary['internet_status'] != 'validated':
            issues.add('NETWORK_UNAVAILABLE')
        if binding and binding.mode == 'vless_cascade':
            if not probe.package_installed(serial, package=V2BOX_PACKAGE, timeout=3, expected_transport_id=transport):
                issues.add('V2BOX_MISSING')
            elif summary['vpn'] is not True:
                issues.add('V2BOX_INACTIVE')
        if binding and binding.mode == 'http_proxy':
            expected = binding.endpoint
            cascade = networks.get_cascade(binding.cascade_id) if binding.cascade_id else networks.get_active_cascade()
            if not expected and cascade:
                expected = f'{cascade.entry_host}:{cascade.entry_port}'
            applied = probe.shell(serial, ['settings', 'get', 'global', 'http_proxy'],
                                  timeout=3, expected_transport_id=transport).strip()
            if not validate_proxy_endpoint(expected) or applied != expected:
                issues.add('PROXY_MISMATCH')
    except ProbeError as exc:
        issues.add(exc.code if exc.code in _STOPS else 'ADB_UNAVAILABLE')
    except (OSError, sqlite3.Error):
        issues.add('NETWORK_UNAVAILABLE')
    return issues


def _notify_telegram(codes: set[str]) -> bool:
    try:
        load_destination().send('Watchdog\n' + '\n'.join(sorted(codes)))
    except TelegramError:
        return False
    return True


def _save_state(path: Path, state: dict) -> None:
    with NamedTemporaryFile(mode='w', dir=path.parent, encoding='utf-8', delete=False) as file:
        temp = Path(file.name)
        try:
            json.dump(state, file, ensure_ascii=False)
            file.flush()
            os.fsync(file.fileno())
            file.close()
            temp.replace(path)
        finally:
            temp.unlink(missing_ok=True)


def _advance_job(job, state, slot, issues, database, adb_path, now, *, window_open, persist) -> None:
    current = state.get(job.id)
    if current and current.get('run_id'):
        report = read_run(database, current['run_id'])
        if report is None:
            current.update(run_id=None, done=True, result='RUN_MISSING')
            _LOG.warning('Запуск расписания %s отсутствует в журнале. Повтор пропущен.', job.id)
            persist()
            return
        if report['status'] in {'running', 'queued'}:
            return
        result = report['targets'][0].get('result') or {}
        retryable = result.get('safe_retry') and (
            result.get('code') == 'RUN_INTERRUPTED'
            or (job.requires_network and result.get('code') == TIMEOUT and bool(issues & _NETWORK))
        )
        current['run_id'] = None
        current['done'] = not retryable or current['attempt'] >= job.retries
        if not current['done']:
            current['attempt'] += 1
            current['retry_at'] = now + min(300, 30 * 2 ** (current['attempt'] - 1))
    if current and not current['done'] and now >= current.get('expires_at', 0):
        current['done'] = True
    if slot is not None and (current is None or (current['done'] and current['slot'] != slot)):
        current = state[job.id] = {
            'slot': slot, 'attempt': 0, 'retry_at': 0, 'expires_at': now + 900,
            'done': False, 'run_id': None,
        }
        persist()
    if current is None or current['done'] or not window_open or now < current['retry_at']:
        return
    if issues & _STOPS or (job.requires_network and issues & _NETWORK):
        return
    # The detached worker deduplicates this ID if we stop between submission and saving state.
    identity = json.dumps([job.id, job.serial, job.scenario, job.params, current['slot'], current['attempt']], sort_keys=True)
    request_id = 'autonomy-' + sha256(identity.encode()).hexdigest()
    try:
        scope = {}
        if 'usb_input' in SCENARIOS[job.scenario].required_capabilities:
            instance = local_adb_server_instance(timeout=2.0)
            transport = USBReadinessProbe(adb_path).check_transport(job.serial, timeout=3).transport_id
            if instance is None or local_adb_server_instance(timeout=2.0) != instance:
                raise RuntimeError('Экземпляр ADB изменился во время проверки расписания.')
            scope = {
                'transport_ids': {job.serial: transport},
                'execution_plan': {'route': 'usb', 'excluded': [], 'adb_server_instance': instance},
            }
        current['run_id'] = start_run(database, [job.serial], scenario=job.scenario,
                                      request_id=request_id, adb_path=adb_path, **scope, **job.params)
    except (OSError, RuntimeError, sqlite3.Error, ValueError, ProbeError):
        # Avoid replaying an acknowledged submission with another ID.
        current['retry_at'] = now + 30
        _LOG.warning('Временно не удалось запустить расписание %s.', job.id)
    persist()


def _tick(config, state, database, adb_path, hub_check, persist, *, dispatch_saved_plans=True) -> None:
    now = int(time())
    local = datetime.fromtimestamp(now, config.zone)
    networks, journal = NetworkStore(), device_input_journal()
    issues = {serial: {'ADB_UNAVAILABLE'} for serial in config.devices}
    if adb_path and config.devices:
        probe = USBReadinessProbe(adb_path)
        with ThreadPoolExecutor(max_workers=min(4, len(config.devices))) as worker:
            jobs = {serial: worker.submit(device_health, probe, serial, config, networks, journal)
                    for serial in config.devices}
            issues = {serial: future.result() for serial, future in jobs.items()}
    hub = set()
    if config.check_hub:
        try:
            if hub_check is None:
                raise HubSettingsError('Не настроена проверка Hub.')
            hub_check()
        except (HubSettingsError, HubClientError, OSError):
            hub.add('HUB_UNAVAILABLE')
    if issues and all('USB_DISCONNECTED' in codes for codes in issues.values()):
        hub.add('USB_FLEET_DISCONNECTED')
    active = {f'{serial}/{code}' for serial, codes in issues.items() for code in codes}
    active.update(f'watchdog/{code}' for code in hub)
    previous = set(state['alerts'])
    for alert in sorted(active - previous):
        _LOG.warning('Watchdog %s', alert)
    for alert in sorted(previous - active):
        _LOG.info('Watchdog восстановлен %s', alert)
    state['alerts'] = sorted(active)
    critical = {alert for alert in active if alert.rsplit('/', 1)[-1] in _CRITICAL}
    sent = set(state.get('sent', ())) & critical
    if config.telegram and critical - sent and now >= state.get('next_alert_attempt', 0):
        state['next_alert_attempt'] = now + 60
        codes = {alert.rsplit('/', 1)[-1] for alert in critical - sent}
        if _notify_telegram(codes):
            sent.update(critical)
        else:
            _LOG.warning('Алерты Telegram временно недоступны.')
    state['sent'] = sorted(sent)
    for job in config.schedules:
        current_slot = job.slot(local, grace_seconds=max(180, 2 * config.poll_seconds))
        _advance_job(job, state['jobs'], current_slot, issues[job.serial], database, adb_path, now,
                     window_open=job.is_active(local), persist=persist)
    if dispatch_saved_plans:
        _dispatch_due_warmups(database, adb_path, config, issues, networks, journal, local)
    state['checked_at'] = local.isoformat()


def _dispatch_due_warmups(database, adb_path, config, issues, networks, journal, local) -> None:
    if not database or not adb_path:
        return
    plans_path = Path(database).with_name('google_warmup_plans.json')
    try:
        due = GoogleWarmupPlanStore(plans_path).due_plans(now=local)
    except WarmupPlanStoreError:
        return
    if not due:
        return
    instance_before = local_adb_server_instance(timeout=2.0)
    if instance_before is None:
        return
    probe = USBReadinessProbe(adb_path)
    ready_devices: dict[str, tuple[str, str | None]] = {}
    for plan in due:
        serial = str(plan.get('device_id') or '').strip()
        if not serial or serial in ready_devices:
            continue
        if serial in issues and (issues[serial] & _STOPS):
            continue
        try:
            if journal.pending(serial) is not None:
                continue
            transport = probe.check_transport(serial, timeout=3).transport_id
        except (ProbeError, InputJournalError, OSError):
            continue
        if local_adb_server_instance(timeout=2.0) != instance_before:
            return
        ready_devices[serial] = (transport, instance_before)
    if ready_devices:
        dispatch_due_warmup_plans(
            database, adb_path=adb_path, ready_devices=ready_devices, plans_path=plans_path, now=local,
        )


def main(argv=None, *, hub_check=None, default_adb: Path | None = None) -> int:
    directory = get_default_storage_dir()
    parser = ArgumentParser(description='Локальный планировщик и Watchdog DroidHub')
    parser.add_argument('--config', type=Path, default=directory / 'autonomy.json')
    parser.add_argument('--database', type=Path, default=directory / 'script-runs.sqlite3')
    parser.add_argument('--state', type=Path, help='Путь к состоянию отдельного фонового запуска.')
    parser.add_argument('--skip-saved-plans', action='store_true',
                        help='Выполнять только явно заданные расписания.')
    parser.add_argument('--adb', type=Path, default=default_adb)
    parser.add_argument('--once', action='store_true')
    parser.add_argument('--validate', action='store_true')
    args = parser.parse_args(argv)
    default_state = (directory / 'autonomy-state.json').resolve()
    state_path = args.state.expanduser().resolve() if args.state else default_state
    lock_path = directory / 'autonomy.lock' if state_path == default_state else state_path.with_suffix('.lock')
    try:
        config = AutonomyConfig.load(args.config)
        if args.validate:
            print(f'Расписаний: {len(config.schedules)}. Устройств: {len(config.devices)}.')
            return 0
        state_path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        with claim_file_lock(lock_path):
            state = json.loads(state_path.read_text()) if state_path.exists() else {'alerts': [], 'jobs': {}}
            def persist():
                _save_state(state_path, state)

            while True:
                adb = find_adb(str(args.adb) if args.adb else None)
                _tick(config, state, args.database, adb.path if adb.found else None, hub_check, persist,
                      dispatch_saved_plans=not args.skip_saved_plans)
                persist()
                if args.once:
                    return 0
                sleep(config.poll_seconds)
    except KeyboardInterrupt:
        return 130
    except (OSError, RuntimeError, KeyError, TypeError, ValueError, sqlite3.Error) as exc:
        _LOG.error('Планировщик остановлен (%s). Проверьте конфигурацию и журнал.', type(exc).__name__)
        return 1


if __name__ == '__main__':
    import sys

    logging.basicConfig(level=logging.INFO)
    sys.exit(main())
