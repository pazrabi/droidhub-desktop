"""Настройки подключения Desktop и доступ к системной Связке ключей macOS."""

from __future__ import annotations

from contextlib import ExitStack
import ctypes as ct
from dataclasses import dataclass
from functools import cached_property
import json
import os
from pathlib import Path
import sys
import tempfile
from typing import Protocol

from desktop.hub_client import HubClient, HubClientError
from desktop.link_storage import get_default_storage_dir


class HubSettingsError(Exception):
    """Безопасное для отображения сообщение о настройках или Связке ключей."""


class HubSettingsCorruptError(HubSettingsError):
    """Файл прочитан, но его содержимое не является настройками подключения."""


class Keychain(Protocol):
    def read(self, account: str) -> str | None: ...
    def write(self, account: str, token: str) -> None: ...
    def delete(self, account: str) -> None: ...


class MacOSKeychain:
    SERVICE = "site.molokohub.droidhub.desktop.hub"
    _AUTH_FAILED = -25293
    _NOT_FOUND = -25300
    _DUPLICATE = -25299
    _INTERACTION_NOT_ALLOWED = -25308
    _UTF8 = 0x08000100

    def __init__(self, *, allow_prompt: bool = False) -> None:
        self._allow_prompt = allow_prompt

    @cached_property
    def _frameworks(self) -> tuple[ct.CDLL, ct.CDLL]:
        if sys.platform != "darwin":
            raise HubSettingsError("Сохранение токена доступно в Связке ключей macOS.")
        ptr = ct.c_void_p
        index = ct.c_long  # CFIndex
        ptr_out = ct.POINTER(ptr)
        try:
            security = ct.CDLL("/System/Library/Frameworks/Security.framework/Security")
            cf = ct.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")
            signatures = (
                (security.SecKeychainGetUserInteractionAllowed, ct.c_int32, [ct.POINTER(ct.c_ubyte)]),
                (security.SecKeychainSetUserInteractionAllowed, ct.c_int32, [ct.c_ubyte]),
                (security.SecItemCopyMatching, ct.c_int32, [ptr, ptr_out]),
                (security.SecItemAdd, ct.c_int32, [ptr, ptr_out]),
                (security.SecItemUpdate, ct.c_int32, [ptr, ptr]),
                (security.SecItemDelete, ct.c_int32, [ptr]),
                (cf.CFStringCreateWithCString, ptr, [ptr, ct.c_char_p, ct.c_uint32]),
                (cf.CFDataCreate, ptr, [ptr, ct.c_char_p, index]),
                (cf.CFDataGetLength, index, [ptr]),
                (cf.CFDataGetBytePtr, ptr, [ptr]),
                (cf.CFDictionaryCreate, ptr, [ptr, ptr_out, ptr_out, index, ptr, ptr]),
                (cf.CFRelease, None, [ptr]),
            )
            for func, result, args in signatures:
                func.restype = result
                func.argtypes = args
        except (AttributeError, OSError):
            raise HubSettingsError("Связка ключей macOS недоступна.") from None
        return security, cf

    def _own(self, stack: ExitStack, ref: int | None) -> int:
        if not ref:
            raise HubSettingsError("Не удалось подготовить запрос в Связку ключей macOS.")
        stack.callback(self._frameworks[1].CFRelease, ref)
        return ref

    def _dictionary(self, stack: ExitStack, values: dict[str, int]) -> int:
        security, cf = self._frameworks
        keys = (ct.c_void_p * len(values))(
            *(ct.c_void_p.in_dll(security, name).value for name in values)
        )
        refs = (ct.c_void_p * len(values))(*values.values())
        key_callbacks = ct.byref(ct.c_byte.in_dll(cf, "kCFTypeDictionaryKeyCallBacks"))
        value_callbacks = ct.byref(ct.c_byte.in_dll(cf, "kCFTypeDictionaryValueCallBacks"))
        return self._own(stack, cf.CFDictionaryCreate(
            None, keys, refs, len(values), key_callbacks, value_callbacks
        ))

    def _item(self, stack: ExitStack, account: str) -> dict[str, int]:
        security, cf = self._frameworks
        service = cf.CFStringCreateWithCString(None, self.SERVICE.encode(), self._UTF8)
        service = self._own(stack, service)
        name = self._own(stack, cf.CFStringCreateWithCString(None, account.encode(), self._UTF8))
        return {
            "kSecClass": ct.c_void_p.in_dll(security, "kSecClassGenericPassword").value,
            "kSecAttrService": service,
            "kSecAttrAccount": name,
        }

    @staticmethod
    def _check(status: int) -> None:
        if status:
            raise HubSettingsError(f"Связка ключей macOS недоступна (код {status}).")

    def read(self, account: str) -> str | None:
        security, cf = self._frameworks
        with ExitStack() as stack:
            item = self._item(stack, account)
            item["kSecReturnData"] = ct.c_void_p.in_dll(cf, "kCFBooleanTrue").value
            if not self._allow_prompt:
                # This app uses the file-based macOS Keychain. Its ACL
                # authorization can display UI even with a SecItem query flag.
                allowed = ct.c_ubyte()
                self._check(security.SecKeychainGetUserInteractionAllowed(ct.byref(allowed)))
                self._check(security.SecKeychainSetUserInteractionAllowed(False))
                stack.callback(security.SecKeychainSetUserInteractionAllowed, allowed.value)
            data = ct.c_void_p()
            status = security.SecItemCopyMatching(self._dictionary(stack, item), ct.byref(data))
            if status == self._NOT_FOUND:
                return None
            if not self._allow_prompt and status in (self._AUTH_FAILED, self._INTERACTION_NOT_ALLOWED):
                raise HubSettingsError("DroidHub требуется разрешение на доступ к токену Hub.")
            self._check(status)
            ref = self._own(stack, data.value)
            try:
                return ct.string_at(cf.CFDataGetBytePtr(ref), cf.CFDataGetLength(ref)).decode()
            except UnicodeError:
                raise HubSettingsError("Сохранённый токен в Связке ключей повреждён.") from None

    def write(self, account: str, token: str) -> None:
        security, cf = self._frameworks
        with ExitStack() as stack:
            item = self._item(stack, account)
            raw = token.encode()
            data = self._own(stack, cf.CFDataCreate(None, raw, len(raw)))
            value = {"kSecValueData": data}
            status = security.SecItemAdd(self._dictionary(stack, item | value), None)
            if status == self._DUPLICATE:
                status = security.SecItemUpdate(
                    self._dictionary(stack, item), self._dictionary(stack, value)
                )
            self._check(status)

    def delete(self, account: str) -> None:
        if sys.platform != "darwin":
            return
        security, _ = self._frameworks
        with ExitStack() as stack:
            status = security.SecItemDelete(self._dictionary(stack, self._item(stack, account)))
            if status != self._NOT_FOUND:
                self._check(status)


@dataclass(frozen=True)
class HubConnectionSettings:
    url: str = ""
    connect_on_startup: bool = True


class HubConnectionStore:
    """Операции с токеном выполняются последовательно в фоновом потоке Desktop."""

    def __init__(self, path: Path | None = None, keychain: Keychain | None = None) -> None:
        self.path = path if path is not None else get_default_storage_dir() / "hub_connection.json"
        self._keychain = keychain if keychain is not None else MacOSKeychain()

    def load(self) -> HubConnectionSettings:
        try:
            raw = self.path.read_bytes()
        except FileNotFoundError:
            return HubConnectionSettings()
        except OSError:
            raise HubSettingsError("Не удалось прочитать файл настроек подключения DroidHub.") from None

        try:
            data = json.loads(raw.decode("utf-8"))
            url = data["url"]
            enabled = data["connect_on_startup"]
            if not isinstance(url, str) or type(enabled) is not bool:
                raise ValueError
            if url:
                HubClient.server_key_for(url)
        except (ValueError, TypeError, KeyError, RecursionError, HubClientError):
            raise HubSettingsCorruptError("Файл настроек подключения DroidHub повреждён.") from None
        return HubConnectionSettings(url, enabled)

    def _save(self, url: str, enabled: bool) -> None:
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.NamedTemporaryFile(
                mode="w", encoding="utf-8", dir=self.path.parent, delete=False
            ) as file:
                temp = Path(file.name)
                try:
                    json.dump({"url": url, "connect_on_startup": enabled}, file)
                    file.close()
                    os.replace(temp, self.path)
                finally:
                    temp.unlink(missing_ok=True)
        except OSError:
            raise HubSettingsError("Не удалось записать настройки подключения DroidHub.") from None

    def read_token(self, url: str) -> str:
        token = self._keychain.read(HubClient.server_key_for(url))
        if not token:
            raise HubSettingsError("В Связке ключей нет токена для этого сервера.")
        return token

    def disable_startup(self) -> None:
        previous = self.load()
        self._save(previous.url, False)
        if previous.url:
            try:
                self._keychain.delete(HubClient.server_key_for(previous.url))
            except HubSettingsError as exc:
                raise HubSettingsError(f"Не удалось удалить сохранённый токен. {exc}") from None

    def save_verified(self, url: str, token: str, enabled: bool) -> None:
        key = HubClient.server_key_for(url)
        try:
            previous = self.load()
        except HubSettingsCorruptError:
            previous = HubConnectionSettings()
        old_key = HubClient.server_key_for(previous.url) if previous.url else None
        if old_key is not None and (not enabled or key != old_key):
            self.disable_startup()
        # Сначала выключаем запуск, чтобы сбой записи не оставил активным старый секрет.
        self._save(url, False)
        if enabled:
            self._keychain.write(key, token)
            self._save(url, True)
