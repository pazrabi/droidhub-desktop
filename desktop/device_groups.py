"""Локальное хранилище сохранённых групп USB-устройств."""

from collections.abc import Sequence
from contextlib import contextmanager
import json
import os
from pathlib import Path
import tempfile
from unicodedata import category

from desktop.link_storage import get_default_storage_dir

SCHEMA_VERSION = 1
MAX_GROUPS = 1000
MAX_NAME_LENGTH = 256
MAX_SERIAL_LENGTH = 256
MAX_SERIALS_PER_GROUP = 1000
_MAX_FILE_BYTES = 8 * 1024 * 1024


class DeviceGroupError(ValueError):
    """Ошибка чтения, записи или валидации группы."""


def _valid_text(value: object, limit: int) -> bool:
    return (isinstance(value, str) and 0 < len(value) <= limit
            and all(category(char) not in {"Cc", "Cs"} for char in value))


def _unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("Дублированные поля JSON")
    return fields


class DeviceGroupStore:
    """Хранит имена групп и точные USB serial на этом компьютере."""

    def __init__(self, path: Path | None = None) -> None:
        self.path = Path(path) if path is not None else get_default_storage_dir() / "device-groups.json"

    def list_groups(self) -> dict[str, tuple[str, ...]]:
        try:
            with self.path.open("rb") as source:
                content = source.read(_MAX_FILE_BYTES + 1)
        except FileNotFoundError:
            return {}
        except OSError as exc:
            raise DeviceGroupError("Не удалось прочитать группы") from exc

        try:
            if len(content) > _MAX_FILE_BYTES:
                raise ValueError("Файл слишком большой")
            data = json.loads(content.decode("utf-8"), object_pairs_hook=_unique_fields)
            if not isinstance(data, dict) or data.keys() != {"version", "groups"}:
                raise ValueError("Неверный формат")
            if type(data["version"]) is not int or data["version"] != SCHEMA_VERSION:
                raise ValueError("Неизвестная версия")
            groups = data["groups"]
            if not isinstance(groups, dict) or len(groups) > MAX_GROUPS:
                raise ValueError("Неверный список групп")
            names = set()
            for name, serials in groups.items():
                folded = name.casefold()
                if (not _valid_text(name, MAX_NAME_LENGTH) or name != name.strip() or folded in names
                        or not isinstance(serials, list) or not self._valid_serials(serials)
                        or len(set(serials)) != len(serials)):
                    raise ValueError("Неверная группа")
                names.add(folded)
        except (ValueError, RecursionError) as exc:
            raise DeviceGroupError("Файл сохранённых групп повреждён") from exc

        return {name: tuple(serials) for name, serials in groups.items()}

    def create(self, name: str, serials: Sequence[str]) -> None:
        if not _valid_text(name, MAX_NAME_LENGTH) or not name.strip():
            raise DeviceGroupError("Введите название группы без управляющих символов")
        if not self._valid_serials(serials):
            raise DeviceGroupError("Выберите устройства для сохранения в группу")
        name = name.strip()
        with self._writing():
            groups = self.list_groups()
            if any(existing.casefold() == name.casefold() for existing in groups):
                raise DeviceGroupError("Группа с таким названием уже существует")
            if len(groups) >= MAX_GROUPS:
                raise DeviceGroupError("Достигнут лимит сохранённых групп")
            groups[name] = tuple(dict.fromkeys(serials))
            self._save(groups)

    def delete(self, name: str) -> None:
        if not _valid_text(name, MAX_NAME_LENGTH):
            raise DeviceGroupError("Некорректное название группы")
        if name not in self.list_groups():
            return
        with self._writing():
            groups = self.list_groups()
            if name in groups:
                del groups[name]
                self._save(groups)

    def rename(self, old_name: str, new_name: str) -> None:
        if not _valid_text(old_name, MAX_NAME_LENGTH):
            raise DeviceGroupError("Некорректное текущее название группы")
        if not _valid_text(new_name, MAX_NAME_LENGTH) or not new_name.strip():
            raise DeviceGroupError("Введите название группы без управляющих символов")
        new_name = new_name.strip()
        with self._writing():
            groups = self.list_groups()
            matched_key = next((k for k in groups if k.casefold() == old_name.strip().casefold()), None)
            if matched_key is None:
                raise DeviceGroupError(f"Группа «{old_name}» не найдена")
            if new_name.casefold() != matched_key.casefold() and any(
                existing.casefold() == new_name.casefold() for existing in groups
            ):
                raise DeviceGroupError("Группа с таким названием уже существует")
            new_groups = {}
            for k, serials in groups.items():
                if k == matched_key:
                    new_groups[new_name] = serials
                else:
                    new_groups[k] = serials
            self._save(new_groups)

    def update(self, name: str, serials: Sequence[str]) -> None:
        if not _valid_text(name, MAX_NAME_LENGTH) or not name.strip():
            raise DeviceGroupError("Некорректное название группы")
        if not self._valid_serials(serials):
            raise DeviceGroupError("Выберите устройства для сохранения в группу")
        name = name.strip()
        with self._writing():
            groups = self.list_groups()
            matched_key = next((k for k in groups if k.casefold() == name.casefold()), None)
            if matched_key is None:
                raise DeviceGroupError(f"Группа «{name}» не найдена")
            groups[matched_key] = tuple(dict.fromkeys(serials))
            self._save(groups)

    @staticmethod
    def _valid_serials(serials: Sequence[str]) -> bool:
        return (isinstance(serials, Sequence) and not isinstance(serials, (str, bytes, bytearray))
                and 0 < len(serials) <= MAX_SERIALS_PER_GROUP
                and all(_valid_text(serial, MAX_SERIAL_LENGTH) for serial in serials))

    @contextmanager
    def _writing(self):
        """Блокирует запись до окончания чтения и атомарной замены файла."""
        try:
            self.path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            lock_fd = os.open(self.path.with_suffix(".lock"), os.O_CREAT | os.O_RDWR, 0o600)
            with os.fdopen(lock_fd, "r+b") as lock:
                if os.name == "nt":
                    import msvcrt

                    msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
                else:
                    import fcntl

                    fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                yield
        except OSError as exc:
            raise DeviceGroupError("Не удалось записать группы. Попробуйте ещё раз") from exc

    def _save(self, groups: dict[str, tuple[str, ...]]) -> None:
        payload = json.dumps({"version": SCHEMA_VERSION, "groups": groups}, ensure_ascii=False).encode("utf-8")
        if len(payload) > _MAX_FILE_BYTES:
            raise DeviceGroupError("Файл групп достиг предельного размера")
        tmp_path = None
        try:
            with tempfile.NamedTemporaryFile("wb", dir=self.path.parent, delete=False) as target:
                tmp_path = Path(target.name)
                target.write(payload)
                target.flush()
                os.fsync(target.fileno())
            os.replace(tmp_path, self.path)
        finally:
            if tmp_path is not None:
                tmp_path.unlink(missing_ok=True)
