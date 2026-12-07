"""Local encrypted account and proxy records shared by Desktop features."""

from __future__ import annotations

import ctypes as ct
import json
import os
import sys
from base64 import b64decode, b64encode
from collections.abc import Collection
from contextlib import contextmanager
from ctypes import wintypes
from dataclasses import asdict, dataclass, field, replace
from pathlib import Path
from tempfile import NamedTemporaryFile
from typing import Protocol
from urllib.parse import urlsplit
from uuid import uuid4

from desktop.file_lock import ReadinessBusyError, claim_file_lock
from desktop.hub_connection_settings import HubSettingsError, MacOSKeychain
from desktop.link_storage import get_default_storage_dir
from desktop.usb_proxy import validate_proxy_endpoint

ACCOUNT_FOLDERS = {"youtube": "YouTube", "tiktok": "TikTok", "instagram": "Instagram", "google": "Google"}
PROXY = "proxy"
FOLDERS = {PROXY: "Прокси", **ACCOUNT_FOLDERS}
_MAX_BYTES = 4 * 1024 * 1024


class VaultError(Exception):
    """A safe, user-facing vault error."""


class _Protector(Protocol):
    def seal(self, data: bytes) -> bytes: ...
    def open(self, data: bytes) -> bytes: ...


class _VaultKeychain(MacOSKeychain):
    SERVICE = "site.molokohub.droidhub.desktop.vault"


class _MacProtector:
    _HEADER = b"DHV1M"
    _KEY_NAME = "vault-master-key"

    def __init__(self, *, allow_prompt: bool) -> None:
        self._keychain = _VaultKeychain(allow_prompt=allow_prompt)

    def _key(self, *, create: bool = False) -> bytes:
        try:
            saved = self._keychain.read(self._KEY_NAME)
            if saved is None and create:
                key = os.urandom(32)
                self._keychain.write(self._KEY_NAME, b64encode(key).decode("ascii"))
                return key
            key = b64decode(saved or "", validate=True)
            if len(key) == 32:
                return key
        except (HubSettingsError, ValueError):
            pass
        raise VaultError("Ключ хранилища недоступен в Связке ключей macOS. Разрешите DroidHub доступ к ключу и повторите загрузку.")

    def seal(self, data: bytes) -> bytes:
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM

        nonce = os.urandom(12)
        return self._HEADER + nonce + AESGCM(self._key(create=True)).encrypt(nonce, data, self._HEADER)

    def open(self, data: bytes) -> bytes:
        from cryptography.exceptions import InvalidTag
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM

        if len(data) < 33 or not data.startswith(self._HEADER):
            raise VaultError("Формат файла хранилища не распознан.")
        nonce, encrypted = data[5:17], data[17:]
        try:
            return AESGCM(self._key()).decrypt(nonce, encrypted, self._HEADER)
        except InvalidTag:
            raise VaultError("Не удалось расшифровать хранилище.") from None


class _DataBlob(ct.Structure):
    _fields_ = [("cbData", wintypes.DWORD), ("pbData", ct.POINTER(ct.c_ubyte))]


class _WindowsProtector:
    _HEADER = b"DHV1W"

    def seal(self, data: bytes) -> bytes:
        return self._HEADER + self._call("CryptProtectData", data)

    def open(self, data: bytes) -> bytes:
        if not data.startswith(self._HEADER):
            raise VaultError("Формат файла хранилища не распознан.")
        return self._call("CryptUnprotectData", data[len(self._HEADER):])

    @staticmethod
    def _call(operation: str, data: bytes) -> bytes:
        protect = getattr(ct.WinDLL("crypt32"), operation)
        blob_ptr = ct.POINTER(_DataBlob)
        protect.argtypes = [blob_ptr, ct.c_void_p, blob_ptr, ct.c_void_p, ct.c_void_p, wintypes.DWORD, blob_ptr]
        protect.restype = wintypes.BOOL
        free = ct.WinDLL("kernel32").LocalFree
        free.argtypes = [ct.c_void_p]
        free.restype = ct.c_void_p

        buffer = (ct.c_ubyte * len(data)).from_buffer_copy(data)
        source = _DataBlob(len(data), buffer)
        result = _DataBlob()
        # Current user scope, with CRYPTPROTECT_UI_FORBIDDEN.
        try:
            if not protect(ct.byref(source), None, None, None, None, 1, ct.byref(result)):
                raise VaultError("Защита хранилища Windows недоступна для текущего пользователя.")
            return ct.string_at(result.pbData, result.cbData)
        finally:
            ct.memset(buffer, 0, len(data))
            if result.pbData:
                ct.memset(result.pbData, 0, result.cbData)
                free(result.pbData)


@dataclass(frozen=True)
class VaultEntry:
    id: str
    revision: int
    folder: str
    title: str = field(repr=False)
    login: str = field(default="", repr=False)
    password: str = field(default="", repr=False)
    recovery_email: str = field(default="", repr=False)
    profile_url: str = field(default="", repr=False)
    proxy_url: str = field(default="", repr=False)
    notes: str = field(default="", repr=False)

    def http_endpoint(self) -> str | None:
        """Address suitable for Android's unauthenticated HTTP proxy setting."""
        if self.folder != PROXY:
            return None
        if validate_proxy_endpoint(self.proxy_url):
            return self.proxy_url
        try:
            url = urlsplit(self.proxy_url)
            if (
                url.scheme != "http" or url.username is not None or url.password is not None
                or url.path not in ("", "/") or "?" in self.proxy_url or "#" in self.proxy_url
                or not url.hostname or url.port is None
            ):
                return None
            address = f"{url.hostname}:{url.port}"
            return address if validate_proxy_endpoint(address) else None
        except ValueError:
            return None

    def vless_uri(self) -> str | None:
        if self.folder != PROXY:
            return None
        try:
            url = urlsplit(self.proxy_url)
            if url.scheme == "vless" and url.username and url.hostname and url.port:
                return self.proxy_url
        except ValueError:
            pass
        return None


class VaultStore:
    """Read by stable ID; update the encrypted snapshot with optimistic revisions."""

    def __init__(
        self, path: Path | None = None, *, allow_prompt: bool = False, protector: _Protector | None = None,
    ) -> None:
        self.path = Path(path if path is not None else get_default_storage_dir() / "vault.dhv").resolve()
        if protector is None:
            if sys.platform == "darwin":
                protector = _MacProtector(allow_prompt=allow_prompt)
            elif sys.platform == "win32":
                protector = _WindowsProtector()
        self._protector = protector

    @property
    def available(self) -> bool:
        return self._protector is not None

    def folders(self) -> dict[str, list[VaultEntry]]:
        grouped = {folder: [] for folder in FOLDERS}
        for entry in self._load().values():
            grouped[entry.folder].append(entry)
        for entries in grouped.values():
            entries.sort(key=lambda entry: (entry.title.casefold(), entry.id))
        return grouped

    def list_entries(self, folder: str) -> list[VaultEntry]:
        if folder not in FOLDERS:
            raise VaultError("Папка хранилища не найдена.")
        return self._list_entries((folder,))

    def list_accounts(self) -> list[VaultEntry]:
        return self._list_entries(ACCOUNT_FOLDERS)

    def _list_entries(self, folders: Collection[str]) -> list[VaultEntry]:
        return sorted(
            (entry for entry in self._load().values() if entry.folder in folders),
            key=lambda entry: (entry.title.casefold(), entry.id),
        )

    def get(self, entry_id: str) -> VaultEntry | None:
        return self._load().get(entry_id)

    def save(self, folder: str, *, previous: VaultEntry | None = None, **values: str) -> VaultEntry:
        with self._edit() as entries:
            if previous is not None:
                self._check_revision(entries, previous)
                if folder != previous.folder:
                    raise VaultError("Выберите исходную папку записи.")
                entry = replace(previous, revision=previous.revision + 1, **values)
            else:
                entry = VaultEntry(uuid4().hex, 1, folder, **values)
            self._validate(entry)
            entries[entry.id] = entry
        return entry

    def delete(self, entry: VaultEntry) -> None:
        with self._edit() as entries:
            self._check_revision(entries, entry)
            del entries[entry.id]

    @staticmethod
    def _check_revision(entries: dict[str, VaultEntry], entry: VaultEntry) -> None:
        if entries.get(entry.id) != entry:
            raise VaultError("Запись изменилась. Откройте её заново перед сохранением или удалением.")

    @staticmethod
    def _validate(entry: VaultEntry) -> None:
        if entry.folder not in FOLDERS or type(entry.revision) is not int or entry.revision < 1:
            raise VaultError("Некорректная папка или версия записи.")
        if len(entry.id) != 32 or any(ch not in "0123456789abcdef" for ch in entry.id):
            raise VaultError("Некорректный ID записи.")
        for key in ("title", "login", "password", "recovery_email", "profile_url", "proxy_url"):
            value = getattr(entry, key)
            limit = 100 if key == "title" else 8192
            if not isinstance(value, str) or len(value) > limit or (value and not value.isprintable()):
                raise VaultError("Проверьте длину полей и уберите переносы строк.")
        if not entry.title.strip():
            raise VaultError("Введите название записи.")
        if not isinstance(entry.notes, str) or len(entry.notes) > 16000 or "\0" in entry.notes:
            raise VaultError("Проверьте длину заметки.")
        if entry.folder == PROXY:
            try:
                link = urlsplit(entry.proxy_url)
                has_uri = bool(link.scheme and link.netloc and not any(ch.isspace() for ch in entry.proxy_url))
            except ValueError:
                has_uri = False
            if not has_uri and not validate_proxy_endpoint(entry.proxy_url):
                raise VaultError("Введите ссылку на прокси или адрес host:port.")
        elif not entry.login.strip():
            raise VaultError("Введите логин или email аккаунта.")

    def _load(self) -> dict[str, VaultEntry]:
        if self._protector is None:
            raise VaultError("Шифрование хранилища доступно на macOS и Windows.")
        try:
            with self.path.open("rb") as source:
                data = source.read(_MAX_BYTES + 1)
        except FileNotFoundError:
            return {}
        except OSError:
            raise VaultError("Не удалось прочитать файл хранилища.") from None
        if len(data) > _MAX_BYTES:
            raise VaultError("Файл хранилища превышает допустимый размер.")
        try:
            archive = json.loads(self._protector.open(data))
            if archive["version"] != 1 or not isinstance(archive["entries"], list):
                raise ValueError
            entries = {}
            for row in archive["entries"]:
                entry = VaultEntry(**row)
                self._validate(entry)
                if entry.id in entries:
                    raise ValueError
                entries[entry.id] = entry
            return entries
        except (TypeError, ValueError, KeyError, RecursionError):
            raise VaultError("Данные хранилища повреждены.") from None

    @contextmanager
    def _edit(self):
        try:
            self.path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            with claim_file_lock(self.path.with_suffix(".lock")):
                entries = self._load()
                yield entries
                self._write(entries)
        except ReadinessBusyError:
            raise VaultError("Хранилище занято. Повторите операцию.") from None
        except OSError:
            raise VaultError("Не удалось записать файл хранилища.") from None

    def _write(self, entries: dict[str, VaultEntry]) -> None:
        raw = json.dumps({"version": 1, "entries": [asdict(entry) for entry in entries.values()]}).encode("utf-8")
        encrypted = self._protector.seal(raw)
        if len(encrypted) > _MAX_BYTES:
            raise VaultError("Хранилище заполнено.")
        with NamedTemporaryFile(dir=self.path.parent, prefix=".vault-", delete=False) as output:
            temp = Path(output.name)
            try:
                output.write(encrypted)
                output.flush()
                os.fsync(output.fileno())
                output.close()
                os.replace(temp, self.path)
            finally:
                temp.unlink(missing_ok=True)
