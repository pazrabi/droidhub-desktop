"""Local configuration for unattended device maintenance."""

from dataclasses import dataclass
from datetime import date, datetime
import json
from pathlib import Path
import re
from zoneinfo import ZoneInfo

from desktop.readiness_scenario import FULL_DIAGNOSTICS, READINESS, USB_DIAGNOSTICS
from desktop.scenario_registry import SCENARIOS


SCHEDULED_SCENARIOS = {READINESS, USB_DIAGNOSTICS, FULL_DIAGNOSTICS, 'package_check', 'google_warmup'}


def _minute(value: str) -> int:
    if not isinstance(value, str) or not re.fullmatch(r'(?:[01][0-9]|2[0-3]):[0-5][0-9]', value):
        raise ValueError('Укажите время в формате ЧЧ:ММ.')
    return int(value[:2]) * 60 + int(value[3:])


def _date(value: str) -> date:
    if not isinstance(value, str) or not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}", value):
        raise ValueError('Укажите дату в формате ГГГГ-ММ-ДД.')
    return date.fromisoformat(value)


def _bounded(value, minimum, maximum, field):
    if type(value) is not int or not minimum <= value <= maximum:
        raise ValueError(f'Некорректное значение {field}.')
    return value


@dataclass(frozen=True)
class Schedule:
    id: str
    serial: str
    scenario: str
    params: dict
    every_seconds: int | None
    at: tuple[int, ...]
    window: tuple[int, int] | None
    retries: int
    requires_network: bool
    start_date: date | None = None
    end_date: date | None = None

    @classmethod
    def parse(cls, row: dict):
        job_id, serial = row['id'], row['serial']
        if not re.fullmatch(r'[a-zA-Z0-9_-]{1,48}', job_id):
            raise ValueError('Некорректный ID расписания.')
        if not serial or serial != serial.strip() or len(serial) > 128 or not serial.isprintable():
            raise ValueError('Некорректный serial в расписании.')
        scenario = row.get('scenario', READINESS)
        if scenario not in SCHEDULED_SCENARIOS:
            raise ValueError('Расписание поддерживает встроенные диагностические сценарии.')
        params = SCENARIOS[scenario].normalize(row.get('params', {}))
        if params.get('check_control'):
            raise ValueError('Проверку с управлением экраном запускайте вручную.')
        interval = row.get('every_seconds')
        at = tuple(sorted({_minute(value) for value in row.get('at', [])}))
        if bool(at) == (interval is not None):
            raise ValueError('Укажите либо every_seconds, либо время at.')
        if interval is not None:
            _bounded(interval, 60, 604800, 'every_seconds')
        window = tuple(map(_minute, row['window'])) if 'window' in row else None
        if window is not None and (len(window) != 2 or window[0] == window[1]):
            raise ValueError('Окно должно содержать два разных времени.')
        requires_network = row.get('requires_network', False)
        if type(requires_network) is not bool:
            raise ValueError('requires_network должен быть true или false.')
        start_date = _date(row['start_date']) if 'start_date' in row else None
        end_date = _date(row['end_date']) if 'end_date' in row else None
        if start_date is not None and end_date is not None and start_date > end_date:
            raise ValueError('Дата окончания предшествует дате начала.')
        return cls(job_id, serial, scenario, params, interval, at, window,
                   _bounded(row.get('retries', 2), 0, 5, 'retries'), requires_network, start_date, end_date)

    def is_active(self, now: datetime) -> bool:
        day = now.date()
        if (self.start_date is not None and day < self.start_date) or (self.end_date is not None and day > self.end_date):
            return False
        if self.window is None:
            return True
        minute = now.hour * 60 + now.minute
        start, end = self.window
        return start <= minute < end if start < end else minute >= start or minute < end

    def slot(self, now: datetime, *, grace_seconds: int) -> str | None:
        if not self.is_active(now):
            return None
        minute = now.hour * 60 + now.minute
        if self.every_seconds is not None:
            return f'i{int(now.timestamp()) // self.every_seconds}'
        current_second = minute * 60 + now.second
        due = [value for value in self.at if 0 <= current_second - value * 60 < grace_seconds]
        if due:
            return f'{now.date().isoformat()}-{due[-1]}'
        return None


@dataclass(frozen=True)
class AutonomyConfig:
    schedules: tuple[Schedule, ...]
    devices: tuple[str, ...]
    zone: ZoneInfo
    poll_seconds: int
    min_battery: int
    max_temperature: int
    check_hub: bool
    telegram: bool

    @classmethod
    def load(cls, path: Path):
        with path.open('rb') as file:
            raw = file.read(65537)
        if len(raw) > 65536:
            raise ValueError('Конфигурация слишком большая.')
        data = json.loads(raw)
        if not isinstance(data, dict):
            raise ValueError('Конфигурация должна содержать JSON-объект.')
        schedules = tuple(map(Schedule.parse, data.get('schedules', [])))
        monitor = data.get('watchdog', {})
        devices = tuple(dict.fromkeys([*monitor.get('devices', []), *(job.serial for job in schedules)]))
        if any(not isinstance(serial, str) or not serial.strip() or serial != serial.strip()
               or len(serial) > 128 or not serial.isprintable() for serial in devices):
            raise ValueError('Некорректный serial в Watchdog.')
        if len({job.id for job in schedules}) != len(schedules) or len(schedules) > 80 or len(devices) > 20:
            raise ValueError('Проверьте уникальность расписаний и лимит устройств.')
        if not devices and not monitor.get('check_hub', False):
            raise ValueError('Укажите устройство, расписание или включите проверку Hub.')
        for flag in ('check_hub', 'telegram'):
            if type(monitor.get(flag, False)) is not bool:
                raise ValueError(f'{flag} должен быть true или false.')
        return cls(schedules, devices, ZoneInfo(data.get('timezone', 'UTC')),
                   _bounded(data.get('poll_seconds', 30), 5, 120, 'poll_seconds'),
                   _bounded(monitor.get('min_battery', 15), 0, 100, 'min_battery'),
                   _bounded(monitor.get('max_temperature', 45), 30, 65, 'max_temperature'),
                   monitor.get('check_hub', False), monitor.get('telegram', False))
