"""Подключение к Hub, USB-мост, привязки и состояние удалённых устройств."""

from __future__ import annotations

import logging
import queue
import time
import tkinter as tk
from collections.abc import Callable
from concurrent.futures import Future, ThreadPoolExecutor
from dataclasses import dataclass, field
from threading import Event, Thread
from tkinter import ttk

from desktop import theme
from desktop.adb_client import AdbClient
from desktop.device_links import DeviceLinkError, LinkRegistry
from desktop.hub_client import HubClient, HubClientError, HubDevice
from desktop.hub_connection_settings import (
    HubConnectionSettings,
    HubConnectionStore,
    HubSettingsError,
)
from desktop.link_service import DeviceLinkService
from desktop.link_storage import normalize_devices_url, open_link_service
from desktop.park_inventory import resolve_hub_startup_url
from desktop.usb_bridge import publish_presence
from desktop.usb_presence_client import USBPresenceClient, USBPresenceClientError

logger = logging.getLogger(__name__)

DEFAULT_HUB_URL = "https://droidhub.molokohub.site"

HUB_REFRESH_INTERVAL = 15

HUB_RETRY_INITIAL = 2

HUB_RETRY_MAX = 60


@dataclass
class _HubSession:
    url: str
    token: str = field(repr=False)
    remember: bool = False
    retry_delay: int = HUB_RETRY_INITIAL
    waiting_for_user: bool = False
    inventory: Callable[[], list[HubDevice]] | None = field(default=None, repr=False)


def _token_paste_button(entry: ttk.Entry) -> ttk.Button:
    def paste(_event: tk.Event | None = None) -> str:
        try:
            token = entry.clipboard_get().strip()
        except tk.TclError:
            return "break"
        if token:
            entry.delete(0, tk.END)
            entry.insert(0, token)
        return "break"

    if entry.tk.call("tk", "windowingsystem") == "aqua":
        entry.bind("<<Paste>>", paste)
    return ttk.Button(entry.master, text="Вставить", command=paste)


class _BridgeTokenDialog(tk.Toplevel):
    def __init__(self, parent: tk.Misc, title: str = "Токен USB-моста") -> None:
        super().__init__(parent)
        self.result: str | None = None
        self.title(title)
        self.transient(parent.winfo_toplevel())
        self.configure(background=theme.BACKGROUND)
        self.resizable(False, False)
        self.bind("<Escape>", lambda _e: self.destroy())
        self.protocol("WM_DELETE_WINDOW", self.destroy)

        body = ttk.Frame(self, padding=16)
        body.pack(fill=tk.BOTH, expand=True)
        ttk.Label(body, text="Введите отдельный токен USB-моста.", style="Header.TLabel").pack(anchor=tk.W, pady=(0, 8))
        row = ttk.Frame(body)
        row.pack(fill=tk.X, pady=(0, 12))
        self.entry = ttk.Entry(row, width=32, show="*", style="Search.TEntry")
        self.entry.pack(side=tk.LEFT, padx=(0, 6))
        _token_paste_button(self.entry).pack(side=tk.LEFT)

        btns = ttk.Frame(body)
        btns.pack(fill=tk.X)
        ttk.Button(btns, text="Отмена", style="Quiet.TButton", command=self.destroy).pack(side=tk.RIGHT, padx=(8, 0))
        ttk.Button(btns, text="Сохранить", style="Primary.TButton", command=self._submit).pack(side=tk.RIGHT)
        self.bind("<Return>", lambda _e: self._submit())
        self.grab_set()
        self.entry.focus_set()
        self.wait_window()

    def _submit(self) -> None:
        value = self.entry.get().strip()
        if not value:
            return
        self.result = value
        self.destroy()


class HubSection:
    """Подключение к Hub, USB-мост, привязки и состояние удалённых устройств."""

    def _init_hub(self, hub_settings: HubConnectionStore | None,
                  hub_inventory: Callable[[], list[HubDevice]] | None) -> None:
        # Очередь и состояние запросов для удалённого сервера DroidHub
        self._hub_queue: queue.Queue = queue.Queue()
        self._current_hub_request_id: int = 0
        self._hub_poll_timer: str | None = None
        self._hub_settings = hub_settings if hub_settings is not None else HubConnectionStore()
        self._hub_inventory = hub_inventory
        self._hub_settings_worker = ThreadPoolExecutor(max_workers=1, thread_name_prefix="HubSettings")
        self._hub_startup_token: Future[str] | None = None
        self._hub_settings_writes: list[Future[None]] = []
        self._hub_session: _HubSession | None = None
        self._hub_due_at: float | None = None
        self._hub_summary: str | None = None
        self._clearing_hub_token = False
        self._requested_devices_url: str | None = None
        self._links_url: str | None = None
        self._link_service: DeviceLinkService | None = None
        self._link_hub_devices: list[HubDevice] = []
        self._link_hub_stale = False
        self._bridge_stop = Event()
        self._bridge_thread: Thread | None = None
        self._bridge_messages: queue.SimpleQueue[str] = queue.SimpleQueue()
        self._bridge_refresh_url: str | None = None

    def _create_hub_tab_widgets(self, parent: ttk.Frame) -> None:
        """Создает элементы управления для вкладки удалённого сервера DroidHub."""
        top_nav = ttk.Frame(parent, padding="0 0 0 4")
        top_nav.pack(fill=tk.X)
        ttk.Button(
            top_nav,
            text="← В Парк",
            style="Quiet.TButton",
            command=self.show_park,
        ).pack(side=tk.LEFT, padx=(0, 8))
        ttk.Label(
            top_nav,
            text="Удалённый сервер DroidHub (Hub)",
            style="Header.TLabel",
            font=theme.BOLD_FONT,
        ).pack(side=tk.LEFT)

        # 1. Панель параметров подключения
        conn_frame = ttk.LabelFrame(parent, text=" Параметры удалённого сервера DroidHub ", padding="10 8 10 8")
        conn_frame.pack(fill=tk.X, padx=0, pady=(6, 4))

        fields_row = ttk.Frame(conn_frame)
        fields_row.pack(fill=tk.X, pady=(2, 6))

        ttk.Label(fields_row, text="URL сервера (HTTPS):").pack(side=tk.LEFT, padx=(0, 4))
        self._hub_url_var = tk.StringVar(master=self.root)
        self._hub_token_var = tk.StringVar(master=self.root)
        self.hub_startup_var = tk.BooleanVar(master=self.root, value=True)
        self.hub_url_entry = ttk.Entry(fields_row, width=32, textvariable=self._hub_url_var)
        self.hub_url_entry.pack(side=tk.LEFT, padx=(0, 12))

        ttk.Label(fields_row, text="Bearer-токен:").pack(side=tk.LEFT, padx=(0, 4))
        self.hub_token_entry = ttk.Entry(fields_row, width=24, show="*", textvariable=self._hub_token_var)
        self.hub_token_entry.pack(side=tk.LEFT, padx=(0, 4))
        self.btn_hub_paste = _token_paste_button(self.hub_token_entry)
        self.btn_hub_paste.pack(side=tk.LEFT)

        actions_row = ttk.Frame(conn_frame)
        actions_row.pack(fill=tk.X, pady=(6, 0))

        self.btn_hub_connect = ttk.Button(
            actions_row,
            text="Подключить и обновить",
            style="Primary.TButton",
            command=self.trigger_hub_refresh,
        )
        self.btn_hub_connect.pack(side=tk.LEFT, padx=(0, 8))

        self.hub_startup_check = ttk.Checkbutton(
            actions_row, text="Подключаться при запуске", variable=self.hub_startup_var,
            command=self._on_hub_startup_changed,
        )
        self.hub_startup_check.pack(side=tk.LEFT, padx=(0, 12))

        self.bridge_button = ttk.Button(actions_row, text="Запустить USB-мост", command=self._toggle_usb_bridge)
        self.bridge_button.pack(side=tk.LEFT, padx=(0, 8))
        self.bridge_status = ttk.Label(actions_row, text="USB-мост остановлен", style="Status.TLabel")
        self.bridge_status.pack(side=tk.LEFT)

        self.hub_status_msg_label = ttk.Label(
            conn_frame, text="Сервер не подключен. Введите URL и токен.",
            style="Status.TLabel", wraplength=820,
        )
        self.hub_status_msg_label.pack(anchor=tk.W, pady=(6, 0))
        self.hub_settings_msg_label = ttk.Label(conn_frame, style="Warning.TLabel", wraplength=820)

        # 2. Таблица устройств удалённого сервера
        table_frame = ttk.Frame(parent, padding="0 4 0 4")
        table_frame.pack(fill=tk.BOTH, expand=True)

        hub_columns = ("name", "online", "battery", "temperature", "screen", "transport")
        self.hub_tree = ttk.Treeview(
            table_frame,
            columns=hub_columns,
            show="headings",
            selectmode="browse",
        )

        self.hub_tree.heading("name", text="Имя устройства", anchor=tk.W)
        self.hub_tree.heading("online", text="Онлайн", anchor=tk.CENTER)
        self.hub_tree.heading("battery", text="Заряд", anchor=tk.CENTER)
        self.hub_tree.heading("temperature", text="Температура", anchor=tk.CENTER)
        self.hub_tree.heading("screen", text="Экран", anchor=tk.CENTER)
        self.hub_tree.heading("transport", text="Маршрут экрана", anchor=tk.CENTER)
        self.hub_tree.tag_configure("stale", foreground=theme.MUTED)

        self.hub_tree.column("name", width=185, stretch=True)
        self.hub_tree.column("online", width=100, stretch=False, anchor=tk.CENTER)
        self.hub_tree.column("battery", width=115, stretch=False, anchor=tk.CENTER)
        self.hub_tree.column("temperature", width=110, stretch=False, anchor=tk.CENTER)
        self.hub_tree.column("screen", width=105, stretch=False, anchor=tk.CENTER)
        self.hub_tree.column("transport", width=120, stretch=False, anchor=tk.CENTER)

        hub_scrollbar = ttk.Scrollbar(table_frame, orient=tk.VERTICAL, command=self.hub_tree.yview)
        self.hub_tree.configure(yscrollcommand=hub_scrollbar.set)

        self.hub_tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        hub_scrollbar.pack(side=tk.RIGHT, fill=tk.Y)

        # 3. Нижняя панель состояния вкладки Hub
        hub_bottom = ttk.Frame(parent, padding="0 4 0 2")
        hub_bottom.pack(fill=tk.X)

        self.hub_summary_label = ttk.Label(
            hub_bottom,
            text="Устройств на сервере: —",
            style="Status.TLabel",
        )
        self.hub_summary_label.pack(side=tk.LEFT)

    def _load_hub_connection(self) -> None:
        settings_error = False
        try:
            settings = self._hub_settings.load()
        except HubSettingsError as exc:
            settings = HubConnectionSettings()
            settings_error = True
            self._show_hub_settings_message(f"{exc} Можно подключиться вручную.")
            self.hub_indicator.configure(text="○ Hub: проверьте настройки")
        startup_url = resolve_hub_startup_url(
            settings.url, connect_on_startup=settings.connect_on_startup and not settings_error,
            default_url=DEFAULT_HUB_URL,
        )
        self._hub_url_var.set(settings.url or DEFAULT_HUB_URL)
        self.hub_startup_var.set(settings.connect_on_startup)
        self._hub_url_var.trace_add("write", self._on_hub_url_changed)
        self._hub_token_var.trace_add("write", self._on_hub_token_changed)
        if startup_url:
            inventory = self._inventory_for_hub(startup_url)
            if inventory is not None:
                self._start_hub_session(startup_url, "", inventory=inventory)
            else:
                self.hub_status_msg_label.config(text="Чтение токена из Связки ключей…")
                self._hub_startup_token = self._hub_settings_worker.submit(
                    self._hub_settings.read_token, startup_url
                )

    def _inventory_for_hub(self, url: str) -> Callable[[], list[HubDevice]] | None:
        if (
            self._hub_inventory is not None
            and HubClient.server_key_for(url) == HubClient.server_key_for(DEFAULT_HUB_URL)
        ):
            return self._hub_inventory
        return None

    def _show_hub_settings_message(self, message: str = "") -> None:
        if message:
            self.hub_settings_msg_label.config(text=message)
            self.hub_settings_msg_label.pack(anchor=tk.W)
        else:
            self.hub_settings_msg_label.pack_forget()

    def _poll_hub_settings(self) -> None:
        startup = self._hub_startup_token
        if startup is not None and startup.done():
            self._hub_startup_token = None
            try:
                token = startup.result()
            except HubSettingsError as exc:
                self._show_hub_settings_message(str(exc))
                self.hub_status_msg_label.config(text="Введите токен и подключитесь вручную.")
                self.hub_indicator.configure(text="○ Hub: нужна авторизация")
            else:
                self._start_hub_session(self.hub_url_entry.get().strip(), token)

        while self._hub_settings_writes and self._hub_settings_writes[0].done():
            try:
                self._hub_settings_writes.pop(0).result()
            except HubSettingsError as exc:
                self._show_hub_settings_message(f"{exc} Можно подключаться вручную.")
            else:
                self._show_hub_settings_message()

    def _invalidate_hub_request(self, *, clear_devices: bool = False) -> None:
        self._current_hub_request_id += 1
        self._hub_due_at = None
        self._hub_startup_token = None
        self._bridge_refresh_url = None
        self.controller.invalidate_hub_request(clear_devices=clear_devices)
        self.btn_hub_connect.config(state=tk.NORMAL)

    def _on_hub_url_changed(self, *_args: str) -> None:
        if self._is_closing:
            return
        self._clearing_hub_token = True
        try:
            self._hub_token_var.set("")
        finally:
            self._clearing_hub_token = False
        self._on_hub_inputs_changed(clear_devices=True)

    def _on_hub_token_changed(self, *_args: str) -> None:
        if not self._is_closing and not self._clearing_hub_token:
            self._on_hub_inputs_changed(clear_devices=False)

    def _on_hub_inputs_changed(self, *, clear_devices: bool) -> None:
        self._invalidate_hub_request(clear_devices=clear_devices)
        self._hub_session = None
        if clear_devices:
            self._requested_devices_url = None
            self._clear_hub_table()
        self._show_hub_error("Параметры изменены. Подключитесь к серверу вручную.")

    def _on_hub_startup_changed(self) -> None:
        if self._is_closing:
            return
        next_refresh = self._hub_due_at
        self._invalidate_hub_request()
        enabled = self.hub_startup_var.get()
        if not enabled:
            self._show_hub_settings_message("Удаление сохранённого токена…")
            self._hub_settings_writes.append(
                self._hub_settings_worker.submit(self._hub_settings.disable_startup)
            )
        session = self._hub_session
        if not enabled and session is not None and session.inventory is not None:
            self._hub_session = None
            self._clear_hub_table()
            self.hub_indicator.configure(text="○ Hub: автоподключение отключено")
            return
        if session is not None and not session.waiting_for_user:
            if session.inventory is None:
                session.remember = enabled or session.remember
            if next_refresh is None or (enabled and session.retry_delay == HUB_RETRY_INITIAL):
                next_refresh = time.monotonic()
            self._hub_due_at = next_refresh
        elif session is None:
            url = self.hub_url_entry.get().strip()
            try:
                inventory = self._inventory_for_hub(url) if enabled else None
            except HubClientError:
                inventory = None
            if inventory is not None:
                self._start_hub_session(url, "", inventory=inventory)
            else:
                self.hub_status_msg_label.config(text="Введите токен и подключитесь вручную.")

    def trigger_hub_refresh(self) -> None:
        """Подключается вручную с учётными данными текущего адреса."""
        if self._is_closing:
            return

        url = self.hub_url_entry.get().strip()
        token = self.hub_token_entry.get().strip()
        if not url:
            self._show_hub_error("Укажите URL сервера DroidHub (HTTPS).")
            return
        try:
            HubClient.server_key_for(url)
        except (HubClientError, ValueError):
            self._show_hub_error("Проверьте URL сервера DroidHub.")
            return
        if not token and self._hub_session is not None and self._hub_session.url == url:
            token = self._hub_session.token
        if not token:
            inventory = self._inventory_for_hub(url)
            if inventory is not None:
                self._invalidate_hub_request()
                self._start_hub_session(url, "", inventory=inventory)
                return
            self._show_hub_error("Укажите токен авторизации (Bearer token).")
            return
        self._invalidate_hub_request()
        self._start_hub_session(url, token, remember=True)

    def _start_hub_session(
        self, url: str, token: str, *, remember: bool = False,
        inventory: Callable[[], list[HubDevice]] | None = None,
    ) -> None:
        endpoint = HubClient.server_key_for(url)
        self._requested_devices_url = endpoint
        if endpoint != self._links_url:
            self._reset_link_server()
        self._hub_session = _HubSession(url, token, inventory=inventory, remember=remember)
        self._hub_due_at = time.monotonic()
        self.hub_status_msg_label.config(
            text="Подключение к серверу DroidHub...",
            style="Status.TLabel",
        )
        self._maybe_request_hub()

    def _maybe_request_hub(self) -> None:
        session = self._hub_session
        if session is None or self._hub_due_at is None or time.monotonic() < self._hub_due_at:
            return
        req_id = self._current_hub_request_id + 1
        transport = {"inventory": session.inventory} if session.inventory is not None else {}
        try:
            started = self.controller.fetch_hub_devices_async(
                base_url=session.url,
                token=session.token,
                result_queue=self._hub_queue,
                request_id=req_id,
                **transport,
            )
        except RuntimeError:
            self._hub_due_at = None
            session.waiting_for_user = True
            self._show_hub_error("Не удалось запустить запрос. Подключитесь вручную.")
            return
        if started is not None:
            self._current_hub_request_id = req_id
            self._hub_due_at = None
            self.btn_hub_connect.config(state=tk.DISABLED)

    def _toggle_usb_bridge(self) -> None:
        if self._bridge_thread is not None:
            self._bridge_stop.set()
            self.bridge_button.state(["disabled"])
            self.bridge_status.config(text="Остановка USB-моста…")
            return

        if not self.controller.adb_info.found or not self.controller.adb_info.path:
            self.bridge_status.config(text="ADB не найден")
            return
        url = self.hub_url_entry.get().strip()
        try:
            endpoint = normalize_devices_url(HubClient.devices_url_for(url))
        except (HubClientError, ValueError):
            self.bridge_status.config(text="Подключитесь к серверу DroidHub по HTTPS")
            return
        if endpoint != self._links_url or self._link_service is None:
            self.bridge_status.config(text="Сначала подключитесь к серверу и настройте привязки")
            return
        registry = self._link_service.registry
        if registry is None:
            self.bridge_status.config(text="Хранилище привязок недоступно")
            return
        token = _BridgeTokenDialog(self.root, title="USB-мост").result
        if not token or self._is_closing:
            return
        try:
            client = USBPresenceClient(endpoint, token, timeout=3.0)
        except USBPresenceClientError:
            self.bridge_status.config(text="Проверьте токен USB-моста")
            return

        # У фонового потока собственный экземпляр реестра, без ссылок на Tk.
        adb = AdbClient(self.controller.adb_info.path)
        self._bridge_stop.clear()
        self._bridge_thread = Thread(
            target=publish_presence,
            args=(client, adb, LinkRegistry(registry.path), self._bridge_stop),
            kwargs={"notify": self._bridge_messages.put, "read_battery": True, "control_screen": True},
            name="DroidHub USB bridge",
        )
        self.hub_url_entry.state(["readonly"])
        self.bridge_button.config(text="Остановить USB-мост")
        self.bridge_status.config(text="Подключение USB-моста…")
        self._bridge_thread.start()

    def _poll_usb_bridge(self) -> None:
        if self._bridge_thread is None:
            return
        while True:
            try:
                message = self._bridge_messages.get_nowait()
            except queue.Empty:
                break
            if not self._bridge_stop.is_set():
                self.bridge_status.config(text=message)
                self._bridge_refresh_url = self.hub_url_entry.get().strip()
        if self._bridge_thread.is_alive():
            return
        self._bridge_thread = None
        self.hub_url_entry.state(["!readonly"])
        self.bridge_button.config(text="Запустить USB-мост", state=tk.NORMAL)
        message = "USB-мост остановлен" if self._bridge_stop.is_set() else "Работа USB-моста прервалась"
        self.bridge_status.config(text=message)
        self._bridge_refresh_url = self.hub_url_entry.get().strip()

    def _poll_hub_queue(self) -> None:
        """Периодически опрашивает очередь результатов от фонового потока хаба в потоке UI."""
        if self._is_closing:
            return

        try:
            self._poll_usb_bridge()
            self._poll_preview()
            self._update_device_names()
            self._poll_hub_settings()
            while not self._hub_queue.empty():
                item = self._hub_queue.get_nowait()
                req_id, devices, err = item

                # Игнорируем устаревшие результаты после нового запроса или закрытия
                if req_id != self._current_hub_request_id or self._is_closing:
                    continue

                self.btn_hub_connect.config(state=tk.NORMAL)
                if err:
                    self._handle_hub_failure(err)
                else:
                    self._handle_hub_success(devices)
            self._refresh_hub_after_bridge()
            self._maybe_request_hub()
        except queue.Empty:
            pass
        except Exception:
            logger.exception("Исключение при опросе очереди хаба")
        finally:
            if not self._is_closing:
                try:
                    if hasattr(self.root, "winfo_exists") and self.root.winfo_exists():
                        self._hub_poll_timer = self.root.after(100, self._poll_hub_queue)
                except Exception:
                    pass

    def _refresh_hub_after_bridge(self) -> None:
        url = self._bridge_refresh_url
        session = self._hub_session
        if url is None:
            return
        if (session is None or session.url != url or session.waiting_for_user
                or session.retry_delay > HUB_RETRY_INITIAL):
            self._bridge_refresh_url = None
        elif self._hub_due_at is not None:
            self._bridge_refresh_url = None
            self._hub_due_at = time.monotonic()

    def _handle_hub_failure(self, error: HubClientError) -> None:
        session = self._hub_session
        if session is not None and getattr(error, "retryable", False):
            delay = session.retry_delay
            self._hub_due_at = time.monotonic() + delay
            session.retry_delay = min(delay * 2, HUB_RETRY_MAX)
            self._show_hub_error(f"Связь потеряна. {error}. Повтор через {delay} с.")
        else:
            if session is not None:
                session.waiting_for_user = True
            self._show_hub_error(f"{error}. Требуется ручное подключение.")

    def _handle_hub_success(self, devices: list[HubDevice]) -> None:
        self._accept_link_server(devices)
        self._render_hub_devices(devices)
        session = self._hub_session
        if session is not None:
            session.retry_delay = HUB_RETRY_INITIAL
            self._hub_due_at = time.monotonic() + HUB_REFRESH_INTERVAL
            if session.remember:
                session.remember = False
                self._hub_settings_writes.append(self._hub_settings_worker.submit(
                    self._hub_settings.save_verified, session.url, session.token,
                    self.hub_startup_var.get(),
                ))

    def _update_link_panel(self) -> None:
        self.link_panel.set_context(
            service=self._link_service,
            local_devices=self._link_usb_devices,
            hub_devices=self._link_hub_devices,
        )

    def _reset_link_server(self) -> None:
        self._links_url = None
        self._link_service = None
        self._link_hub_devices = []
        self._link_hub_stale = False
        self._update_link_panel()
        self._update_device_names(force_clear=True)

    def _accept_link_server(self, devices: list[HubDevice]) -> None:
        url = self._requested_devices_url
        if url is None or not url.startswith("https://"):
            return
        if self._links_url != url:
            try:
                self._link_service = open_link_service(url)
            except (DeviceLinkError, OSError, ValueError):
                self.hub_status_msg_label.config(
                    text="Не удалось открыть хранилище USB-привязок", style="Warning.TLabel"
                )
                return
            self._links_url = url
        self._link_hub_devices = list(devices)
        self._link_hub_stale = False
        self._update_link_panel()
        self._update_device_names()

    def _render_hub_devices(self, devices: list[HubDevice]) -> None:
        """Отрисовывает полученный список устройств хаба в таблице (в главном потоке Tk)."""
        try:
            if self._is_closing or (hasattr(self.root, "winfo_exists") and not self.root.winfo_exists()):
                return
        except Exception:
            return

        for item in self.hub_tree.get_children():
            self.hub_tree.delete(item)

        online_count = 0
        offline_count = 0

        for dev in devices:
            has_additive = any(
                k in dev.extra
                for k in ("usb_screen_available", "usb_battery_available", "tailscale_available")
            )
            if has_additive:
                usb_screen = dev.extra.get("usb_screen_available")
                usb_battery = dev.extra.get("usb_battery_available")
                ts_avail = dev.extra.get("tailscale_available")

                routes: list[str] = []
                if usb_screen is True or (usb_screen is None and dev.extra.get("transport") == "usb"):
                    routes.append("USB")
                if ts_avail is True or (ts_avail is None and dev.online and dev.extra.get("transport") == "tailscale"):
                    routes.append("Tailscale")

                if routes:
                    transport_label = ", ".join(routes)
                elif usb_screen is False and ts_avail is False:
                    transport_label = "Офлайн"
                else:
                    transport = dev.extra.get("transport")
                    transport_label = {"usb": "USB", "tailscale": "Tailscale", "offline": "Офлайн"}.get(transport, "—")

                is_online = (
                    bool(dev.online)
                    or usb_screen is True
                    or usb_battery is True
                    or ts_avail is True
                    or dev.extra.get("transport") == "usb"
                )
            else:
                transport = dev.extra.get("transport")
                transport_label = "—"
                if isinstance(transport, str):
                    transport_label = {"usb": "USB", "tailscale": "Tailscale", "offline": "Офлайн"}.get(transport, "—")
                is_online = dev.online or transport == "usb"

            if is_online:
                online_count += 1
                online_status = "● Онлайн"
            else:
                offline_count += 1
                online_status = "○ Офлайн"

            if dev.battery is not None:
                battery_str = f"{dev.battery}%"
                if dev.charging:
                    battery_str += " (зарядка)"
            else:
                battery_str = "—"

            if dev.temperature is not None:
                temp_str = f"{dev.temperature:.1f} °C"
            else:
                temp_str = "—"

            if dev.screen_on is True:
                screen_str = "Включен"
            elif dev.screen_on is False:
                screen_str = "Выключен"
            else:
                screen_str = "—"

            name_str = dev.name if dev.name else dev.id

            self.hub_tree.insert(
                "",
                tk.END,
                values=(
                    name_str,
                    online_status,
                    battery_str,
                    temp_str,
                    screen_str,
                    transport_label,
                ),
            )

        self._hub_summary = (
            f"Всего устройств на сервере: {len(devices)} (Онлайн: {online_count}, Офлайн: {offline_count})"
        )
        self.hub_summary_label.config(text=self._hub_summary)
        self.hub_status_msg_label.config(text="Данные обновлены", style="Success.TLabel")
        self.hub_indicator.configure(text="● Hub: онлайн", style="Status.TLabel")
        self._link_hub_stale = False
        self._link_hub_devices = list(devices)
        self._update_park_inventory()

    def _clear_hub_table(self) -> None:
        self._hub_summary = None
        for item in self.hub_tree.get_children():
            self.hub_tree.delete(item)

    def _show_hub_error(self, err_text: str) -> None:
        """Отображает безопасное сообщение об ошибке хаба."""
        try:
            if self._is_closing or (hasattr(self.root, "winfo_exists") and not self.root.winfo_exists()):
                return
        except Exception:
            return

        if self._links_url is not None and self._links_url == self._requested_devices_url:
            self._link_hub_stale = True
            self._update_link_panel()
            self._update_device_names()
        elif self._links_url is not None:
            self._reset_link_server()

        self.btn_hub_connect.config(state=tk.NORMAL)
        self.hub_status_msg_label.config(text=err_text, style="Warning.TLabel")
        self.hub_indicator.configure(text="▲ Hub: устаревшие данные" if self._hub_summary else "○ Hub: отключён", style="Warning.TLabel")
        self._update_park_inventory()
        if self._hub_summary is None:
            self.hub_summary_label.config(text="Сервер: ошибка подключения")
        else:
            for item in self.hub_tree.get_children():
                self.hub_tree.item(item, tags=("stale",))
            self.hub_summary_label.config(text=f"{self._hub_summary} · Данные устарели")
