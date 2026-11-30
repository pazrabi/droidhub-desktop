"""Пользовательский интерфейс DroidHub Desktop Controller на базе tkinter (stdlib)."""

from __future__ import annotations

from collections.abc import Callable, Iterable
from concurrent.futures import Future, ThreadPoolExecutor
from dataclasses import dataclass, field
from datetime import datetime
from functools import partial
import json
import logging
import platform
import queue
import re
import sqlite3
from threading import Event, Thread
import time
import tkinter as tk
from tkinter import filedialog, messagebox, simpledialog, ttk
from uuid import uuid4

from desktop import __version__, theme
from desktop.adb_client import AdbClient, DeviceInfo, has_transport_conflict, is_network_serial
from desktop.android_network import inspect_android_network
from desktop.controller import AppController
from desktop.device_aliases import DeviceAliasError, DeviceAliasStore
from desktop.device_groups import DeviceGroupError, DeviceGroupStore
from desktop.device_inspector import DeviceInspectorPanel, InspectorUSBConnection
from desktop.device_links import DeviceLinkError, LinkRegistry
from desktop.diagnostic_phone_picker import DiagnosticPhonePicker
from desktop.gateway_lab_dialog import GatewayLabDialog
from desktop.hub_client import HubClient, HubClientError, HubDevice
from desktop.hub_connection_settings import HubConnectionSettings, HubConnectionStore, HubSettingsError
from desktop.link_panel import DeviceLinkPanel
from desktop.link_service import DeviceLinkService, is_valid_usb_device
from desktop.link_storage import get_default_storage_dir, normalize_devices_url, open_link_service
from desktop.park_inventory import build_park_inventory, resolve_hub_startup_url
from desktop.park_view import DeviceRow, ParkView
from desktop.phone_card_state import describe_phone_state
from desktop.phone_card_view import PhoneCardView
from desktop.preview_feed import PreviewFeed
from desktop.preview_grid import PreviewGrid
from desktop.proxy_dialog import USBProxyDialog
from desktop.readiness_scenario import FULL_DIAGNOSTICS, PHONE_DIAGNOSTICS, READINESS, USB_DIAGNOSTICS
from desktop.run_history import RunHistoryError, get_run as read_saved_run, list_runs
from desktop.run_history_view import RunHistoryView
from desktop.route_check import verify_android_route
from desktop.scenario_registry import SCENARIOS
from desktop.scenario_scope import is_transport_id, validate_transport_ids
from desktop.scenario_worker import cancel_run, read_run, start_run
from desktop.script_catalog_view import ScriptCatalogView
from desktop.scripts_view import ScriptsView
from desktop.scrcpy_launch_queue import ScrcpyLaunchQueue
from desktop.support_report import build_support_report, write_support_archive
from desktop.usb_bridge import publish_presence
from desktop.usb_diagnostics import summarize_usb_devices
from desktop.usb_presence_client import USBPresenceClient, USBPresenceClientError
from desktop.usb_preview import _device_connection_key
from desktop.network_profiles import NetworkProfiles
from desktop.network_service import NetworkService
from desktop.network_view import NetworkView
from desktop.vault_store import VaultStore
from desktop.vault_view import VaultView, choose_http_proxy
from desktop.usb_setup_status import assess_usb_setup
from desktop.usb_setup_view import UsbSetupView

logger = logging.getLogger(__name__)

DEFAULT_HUB_URL = "https://droidhub.molokohub.site"
HUB_REFRESH_INTERVAL = 15
HUB_RETRY_INITIAL = 2
HUB_RETRY_MAX = 60
HISTORY_PAGE_SIZE = 50
PHONE_BATTERY_FRESH_SECONDS = 60
_LEGACY_DIAGNOSTICS = {"diagnostics", READINESS, USB_DIAGNOSTICS, PHONE_DIAGNOSTICS}

_CARD_USB_LABELS = {
    "ready": "Готов · USB", "unauthorized": "Ждёт авторизации",
    "offline": "Офлайн", "unverified": "USB не подтверждён",
    "ambiguous": "Неоднозначная запись ADB", "disconnected": "Нет связи",
}
_CARD_HUB_LABELS = {
    "available": "Привязан · Онлайн", "stale": "Привязан · Старые данные",
    "unlinked": "Не привязан", "unavailable": "Недоступен",
}
_CARD_REASONS = {
    "ADB_MISSING": "ADB недоступен.",
    "USB_AUTH_REQUIRED": "Подтвердите USB-отладку на телефоне.",
    "USB_OFFLINE": "Телефон не отвечает через ADB.",
    "USB_UNVERIFIED": "ADB не подтвердил USB-подключение.",
    "USB_AMBIGUOUS": "ADB видит несколько записей для этого телефона.",
    "USB_DISCONNECTED": "Подключите телефон по USB.",
    "DEVICE_BUSY": "Дождитесь завершения проверки телефона.",
    "SCRCPY_MISSING": "Для открытия экрана требуется scrcpy.",
}
_SCENARIO_USB_REASONS = {
    "unauthorized": _CARD_REASONS["USB_AUTH_REQUIRED"],
    "offline": _CARD_REASONS["USB_OFFLINE"],
    "unverified": _CARD_REASONS["USB_UNVERIFIED"],
    "ambiguous": _CARD_REASONS["USB_AMBIGUOUS"],
    "disconnected": _CARD_REASONS["USB_DISCONNECTED"],
}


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
        entry.bind("<Command-v>", paste)
    return ttk.Button(entry.master, text="Вставить", command=paste)


class _BridgeTokenDialog(simpledialog.Dialog):
    def body(self, master: tk.Misc) -> ttk.Entry:
        ttk.Label(
            master, text="Введите отдельный токен USB-моста.",
        ).pack(anchor=tk.W, pady=(0, 6))
        row = ttk.Frame(master)
        row.pack(fill=tk.X)
        self.entry = ttk.Entry(row, width=32, show="*")
        self.entry.pack(side=tk.LEFT, padx=(0, 4))
        _token_paste_button(self.entry).pack(side=tk.LEFT)
        return self.entry

    def validate(self) -> bool:
        return bool(self.entry.get().strip())

    def apply(self) -> None:
        self.result = self.entry.get().strip()


class DesktopApp:
    """Главное окно настольного приложения DroidHub."""

    def __init__(
        self,
        root: tk.Tk,
        controller: AppController | None = None,
        *,
        hub_settings: HubConnectionStore | None = None,
        hub_inventory: Callable[[], list[HubDevice]] | None = None,
    ) -> None:
        self.root = root
        self.controller = controller or AppController()

        self.root.title("DroidHub")
        width = max(940, min(1040, root.winfo_screenwidth() - 72))
        height = max(540, min(620, root.winfo_screenheight() - 112))
        self.root.geometry(f"{width}x{height}")
        self.root.minsize(940, 540)

        # Выбранные серийные номера (чекбоксы)
        self.checked_serials: set[str] = set()

        # Флаги состояния и жизненного цикла
        self._is_closing = False
        self._cleaned_up = False

        # Открытые диалоговые окна
        self._open_dialogs: list[tk.Toplevel] = []

        # Флаг автообновления с явным указанием master=self.root
        self.auto_refresh_var = tk.BooleanVar(master=self.root, value=True)
        self._timer_id: str | None = None

        # Очередь и опрос для локальных устройств (USB / ADB)
        self._device_queue: queue.Queue = queue.Queue()
        self._device_poll_timer: str | None = None
        self._usb_inventory_state = "pending"
        self._usb_inventory_error: str | None = None
        self._usb_setup_view: UsbSetupView | None = None
        self._usb_setup_window: tk.Toplevel | None = None
        self._scenario_launch_worker = ThreadPoolExecutor(max_workers=1, thread_name_prefix="ScenarioLaunch")
        self._confirmed_script_scope: tuple[dict[str, str], str | None] | None = None
        self._confirmed_script_exclusions: list[dict[str, str]] = []
        self._readiness_start: Future[str] | None = None
        self._readiness_run: dict | None = None
        self._readiness_poll_timer: str | None = None
        self._history_rows: list[dict] = []
        self._phone_batteries: dict[str, tuple[int, float]] = {}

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
        self._link_usb_devices: list[DeviceInfo] = []
        self._link_hub_devices: list[HubDevice] = []
        self._link_hub_stale = False
        self._bridge_stop = Event()
        self._bridge_thread: Thread | None = None
        self._bridge_messages: queue.SimpleQueue[str] = queue.SimpleQueue()
        self._bridge_refresh_url: str | None = None
        self._preview_worker: PreviewFeed | None = None
        self._preview_paths: tuple[str, str | None, str | None] | None = None
        self._pending_scrcpy: list[str] = []
        self.launch_queue: ScrcpyLaunchQueue | None = getattr(self.controller, "launch_queue", None)
        if self.launch_queue is None:
            mgr = getattr(self.controller, "scrcpy_manager", None)
            if mgr is not None:
                self.launch_queue = ScrcpyLaunchQueue(
                    manager=mgr,
                    get_device_fn=getattr(self.controller, "get_device", None),
                )
        self._inspector_handoff: frozenset[str] = frozenset()
        if self.launch_queue is not None:
            self.launch_queue.is_video_active_fn = self._is_video_active_for_serial
            self.launch_queue.get_title_fn = self._get_device_title
            self.launch_queue.is_inspector_active_fn = self._is_inspector_active_for_serial

        self._feedback_message: str | None = None
        self._feedback_style: str = "Status.TLabel"
        self._feedback_expires_at: float = 0.0
        self._previous_queue_feedback: dict[str, str] = {}
        self._accepted_device_names: dict[str, str] = {}
        self._device_groups = DeviceGroupStore()
        self._device_aliases = DeviceAliasStore(get_default_storage_dir() / "device-aliases.json")
        try:
            self._local_device_names = self._device_aliases.list_aliases()
        except DeviceAliasError:
            self._local_device_names = {}
            logger.warning("Не удалось загрузить локальные имена телефонов")
        self._last_target_signature: tuple[tuple, tuple | None] | None = None
        self._preview_connection_keys: dict[str, tuple[str, str | None, str | None]] = {}
        self._preview_sources: dict[str, str | None] = {}

        theme.install(self.root)
        self._create_widgets()
        self._load_hub_connection()

        # Протокол закрытия окна и обработчик события уничтожения окна Tk
        self.root.protocol("WM_DELETE_WINDOW", self.on_close)
        try:
            self.root.bind("<Destroy>", self._on_root_destroy, add="+")
        except Exception:
            pass

        # Первичное обновление
        self.trigger_refresh()
        # Запуск цикла автообновления
        self._schedule_auto_refresh()
        # Запуск циклов опроса очередей в UI-потоке
        self._poll_device_queue()
        self._poll_hub_queue()

    def _on_root_destroy(self, event: tk.Event) -> None:
        """Обрабатывает событие <Destroy> на случай прямого уничтожения корневого окна."""
        if getattr(event, "widget", None) == self.root:
            self._cleanup()

    def _create_widgets(self) -> None:
        header = ttk.Frame(self.root, padding=(16, 8))
        header.pack(fill=tk.X)
        header.columnconfigure(2, weight=1)

        brand = ttk.Frame(header)
        brand.grid(row=0, column=0, sticky="w")
        mark = tk.Canvas(brand, width=32, height=32, background=theme.BACKGROUND, highlightthickness=0)
        theme.draw_mark(mark)
        mark.pack(side=tk.LEFT, padx=(0, 8))
        ttk.Label(brand, text="DroidHub", style="Brand.TLabel").pack(side=tk.LEFT)

        navigation = ttk.Frame(header)
        navigation.grid(row=0, column=1, sticky="w", padx=(14, 0))
        self.extra_menu_btn = ttk.Menubutton(header, text="Дополнительно", style="Toolbar.TMenubutton")
        self.extra_menu_btn.grid(row=0, column=2, sticky="e")
        self.extra_menu = tk.Menu(self.extra_menu_btn, tearoff=0)
        self.extra_menu_btn["menu"] = self.extra_menu

        self.extra_menu.add_command(
            label="Пути к утилитам…",
            command=self.show_paths_dialog,
        )
        self.extra_menu.add_command(
            label="Настройка USB…",
            command=self.show_usb_setup,
        )
        self.extra_menu.add_command(
            label="Шлюз стенда · Симуляция…",
            command=self._open_gateway_lab,
        )
        self.extra_menu.add_command(
            label="Справка",
            command=self.show_help_dialog,
        )

        tk.Frame(self.root, height=1, bg=theme.BORDER_SUBTLE).pack(fill=tk.X)

        bottom_frame = ttk.Frame(self.root, padding=(18, 6))
        bottom_frame.pack(fill=tk.X, side=tk.BOTTOM)
        tk.Frame(self.root, height=1, bg=theme.BORDER_SUBTLE).pack(fill=tk.X, side=tk.BOTTOM)

        self.version_label = ttk.Label(bottom_frame, text=__version__, style="Status.TLabel")
        self.version_label.pack(side=tk.RIGHT)
        self.summary_label = ttk.Label(bottom_frame, text="Поиск устройств…", style="Status.TLabel")
        self.summary_label.pack(side=tk.LEFT)
        self.scrcpy_status_label = ttk.Label(bottom_frame, style="Status.TLabel")
        self.scrcpy_status_label.pack(side=tk.RIGHT, padx=(0, 16))
        self.adb_status_label = ttk.Label(bottom_frame, style="Status.TLabel")
        self.adb_status_label.pack(side=tk.RIGHT, padx=16)
        self.hub_indicator = ttk.Label(bottom_frame, text="○ Hub: отключён", style="Status.TLabel")
        self.status_msg_label = ttk.Label(bottom_frame, style="Status.TLabel")
        self.status_msg_label.pack(side=tk.RIGHT, padx=(8, 4))
        self._update_binary_status_labels()

        self.notebook = ttk.Notebook(self.root, style="Workspace.TNotebook")
        self.notebook.pack(fill=tk.BOTH, expand=True)

        # Основной путь: строго «Парк» → «Скрипты» → «Экран телефона»
        self.preview_grid = PreviewGrid(
            self.notebook,
            open_devices=self._open_preview_devices,
            on_open_selection=lambda serials, feedback: self._open_preview_devices(
                serials, skipped=feedback
            ),
            close_devices=self._close_preview_devices,
            configure_proxy=self._open_selected_usb_proxy_dialog,
            group_store=self._device_groups,
            on_run_script=self._open_scripts,
            scenario_blocker=self._scenario_usb_blocker,
        )
        self.preview_grid.retain_disconnected = True
        self.park_view = self.preview_grid
        self.notebook.add(self.preview_grid, text="Парк")

        self.phone_card = PhoneCardView(
            self.preview_grid.details_host,
            on_check=self._check_phone_from_card,
            on_open_screen=self._open_screen_from_card,
            on_diagnostics=self._show_phone_diagnostics,
            on_rename=self._rename_phone,
            on_network=self._open_network_from_card,
        )
        self.phone_card.pack(fill=tk.BOTH, expand=True)
        self.preview_grid.tree.bind("<<TreeviewSelect>>", self._refresh_phone_card, add="+")

        self.tab_scripts = ttk.Notebook(self.notebook, padding=(18, 10, 18, 10))
        self.notebook.add(self.tab_scripts, text="Скрипты")

        self.script_catalog_view = ScriptCatalogView(
            self.tab_scripts,
            on_open=self._open_script_by_id,
        )
        self.tab_scripts.add(self.script_catalog_view, text="Каталог")

        self.scripts_view = ScriptsView(
            self.tab_scripts,
            on_start_scenario=self._start_usb_scenario,
            on_choose_targets=self._choose_diagnostic_phones,
            on_confirm_scope=self._confirm_script_scope,
            on_cancel=self._cancel_readiness,
            on_retry=self._retry_readiness,
            on_new_run=self._new_readiness_run,
        )
        self.history_view = RunHistoryView(
            self.tab_scripts,
            on_open=self._open_saved_run,
            on_refresh=self._refresh_run_history,
            on_load_more=self._load_more_run_history,
            on_export=self._export_saved_run,
        )
        self.tab_scripts.add(self.history_view, text="История запусков")
        self.tab_scripts.bind("<<NotebookTabChanged>>", self._on_script_tab_changed)

        self.vault_store = VaultStore(allow_prompt=True)
        self.network_service = NetworkService()
        self.network_view = NetworkView(
            self.notebook,
            service=self.network_service,
            get_adb=lambda: AdbClient(self.controller.adb_info.path) if self.controller.adb_info.found and self.controller.adb_info.path else None,
            get_devices=lambda: list(self._link_usb_devices),
            get_device_label=lambda serial: (
                self._local_device_names.get(serial)
                or self._accepted_device_names.get(serial)
                or serial
            ),
            get_saved_proxy=lambda parent: choose_http_proxy(parent, self.vault_store),
        )
        self.notebook.add(self.network_view, text="Сеть")

        self.vault_view = VaultView(self.notebook, store=self.vault_store)
        self.notebook.add(self.vault_view, text="Хранилище")

        self.inspector_panel = DeviceInspectorPanel(
            self.notebook,
            adb_client=getattr(self.controller, "adb_client", None),
            scrcpy_manager=getattr(self.controller, "scrcpy_manager", None),
            on_back=self._close_inspector,
        )
        self.notebook.add(self.inspector_panel, text="Экран телефона")

        self._navigation_buttons = {}
        for page, label in (
            (self.park_view, "Парк"),
            (self.network_view, "Сеть"),
            (self.tab_scripts, "Скрипты"),
            (self.vault_view, "Хранилище"),
            (self.inspector_panel, "Экран телефона"),
        ):
            button = ttk.Button(
                navigation, text=label, style="Nav.TButton",
                command=lambda tab=page: self.notebook.select(tab),
            )
            button.pack(side=tk.LEFT, padx=2)
            button.bind("<Return>", lambda _event, control=button: control.invoke())
            self._navigation_buttons[str(page)] = button
        self._navigation_buttons[str(self.park_view)].configure(style="Current.Nav.TButton")

        # Внутренние скрытые вкладки (для совместимости со старыми хранилищами и тестами)
        self.tab_usb = ttk.Frame(self.notebook, padding=(0, 12, 0, 0))
        self.notebook.add(self.tab_usb, text="☰ Список устройств (USB)", state="hidden")
        self._create_usb_tab_widgets(self.tab_usb)

        self.tab_hub = ttk.Frame(self.notebook, padding=(0, 12, 0, 0))
        self.notebook.add(self.tab_hub, text="☁ Удалённый сервер", state="hidden")
        self._create_hub_tab_widgets(self.tab_hub)

        self.link_panel = DeviceLinkPanel(
            self.notebook,
            on_back=self.show_park,
        )
        self.notebook.add(self.link_panel, text="🔗 Привязки", state="hidden")
        orig_link = getattr(self.link_panel, "_on_link_click", None)
        if callable(orig_link):
            def _hooked_link() -> None:
                orig_link()
                self._update_device_names()
            self.link_panel._on_link_click = _hooked_link
            if hasattr(self.link_panel, "_link_button"):
                self.link_panel._link_button.config(command=_hooked_link)

        orig_unlink = getattr(self.link_panel, "_on_unlink_click", None)
        if callable(orig_unlink):
            def _hooked_unlink() -> None:
                orig_unlink()
                self._update_device_names()
            self.link_panel._on_unlink_click = _hooked_unlink
            if hasattr(self.link_panel, "_unlink_button"):
                self.link_panel._unlink_button.config(command=_hooked_unlink)

        self._update_link_panel()

        self._extra_tabs = (
            self.tab_usb,
            self.tab_hub,
            self.link_panel,
        )
        for tab in self._extra_tabs:
            self.notebook.hide(tab)

        self._active_notebook_tab = None
        self.notebook.bind("<<NotebookTabChanged>>", self._on_preview_tab_changed, add="+")
        self.notebook.enable_traversal()
        self.root.bind("<Escape>", self._on_navigation_escape, add="+")

    def _create_usb_tab_widgets(self, parent: ttk.Frame) -> None:
        """Создает элементы управления для вкладки локальных USB-устройств."""
        toolbar = ttk.Frame(parent, padding="0 4 0 4")
        toolbar.pack(fill=tk.X)

        back_btn = ttk.Button(
            toolbar,
            text="← В Парк",
            style="Quiet.TButton",
            command=self.show_park,
        )
        back_btn.pack(side=tk.LEFT, padx=(0, 8))

        refresh_btn = ttk.Button(toolbar, text="Обновить", command=self.trigger_refresh)
        refresh_btn.pack(side=tk.LEFT, padx=(0, 6))

        auto_check = ttk.Checkbutton(
            toolbar,
            text="Автообновление",
            variable=self.auto_refresh_var,
        )
        auto_check.pack(side=tk.LEFT, padx=6)

        # Кнопки групповых действий
        start_selected_btn = ttk.Button(
            toolbar,
            text="Открыть выбранные USB",
            style="Primary.TButton",
            command=self.start_selected_usb,
        )
        start_selected_btn.pack(side=tk.LEFT, padx=12)

        stop_all_btn = ttk.Button(
            toolbar,
            text="Закрыть все окна",
            command=self.stop_all_scrcpy,
        )
        stop_all_btn.pack(side=tk.LEFT, padx=4)

        self.btn_retry_failed = ttk.Button(
            toolbar,
            text="Повторить сбои",
            command=self.retry_failed_scrcpy,
            state=tk.DISABLED,
        )
        self.btn_retry_failed.pack(side=tk.LEFT, padx=4)

        self.usb_diagnostics_label = ttk.Label(
            parent, text="USB · Ожидание списка ADB", style="Status.TLabel",
        )
        self.usb_diagnostics_label.pack(fill=tk.X, padx=4, pady=(4, 2))

        # Таблица обнаруженных устройств
        table_frame = ttk.Frame(parent, padding="0 4 0 4")
        table_frame.pack(fill=tk.BOTH, expand=True)

        columns = ("serial", "model", "type", "state", "scrcpy")
        self.tree = ttk.Treeview(
            table_frame,
            columns=columns,
            show="tree headings",
            selectmode="browse",
        )

        self.tree.heading("#0", text="[✓] Выбор", anchor=tk.W)
        self.tree.heading("serial", text="Серийный номер / ID", anchor=tk.W)
        self.tree.heading("model", text="Модель", anchor=tk.W)
        self.tree.heading("type", text="Тип подключения", anchor=tk.CENTER)
        self.tree.heading("state", text="Состояние ADB", anchor=tk.CENTER)
        self.tree.heading("scrcpy", text="Окно scrcpy", anchor=tk.CENTER)

        self.tree.column("#0", width=80, stretch=False)
        self.tree.column("serial", width=180, stretch=True)
        self.tree.column("model", width=180, stretch=True)
        self.tree.column("type", width=140, stretch=False, anchor=tk.CENTER)
        self.tree.column("state", width=220, stretch=True, anchor=tk.CENTER)
        self.tree.column("scrcpy", width=120, stretch=False, anchor=tk.CENTER)

        scrollbar = ttk.Scrollbar(table_frame, orient=tk.VERTICAL, command=self.tree.yview)
        self.tree.configure(yscrollcommand=scrollbar.set)

        self.tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrollbar.pack(side=tk.RIGHT, fill=tk.Y)

        # События таблицы
        self.tree.bind("<Button-1>", self._on_tree_click)
        self.tree.bind("<Double-1>", self._on_tree_double_click)
        self.tree.bind("<space>", self._on_tree_space)
        self.tree.bind("<Button-3>", self._on_context_menu)
        if platform.system() == "Darwin":
            self.tree.bind("<Button-2>", self._on_context_menu)

        # Контекстное меню
        self.menu = tk.Menu(self.root, tearoff=0)
        self.menu.add_command(label="▶ Запустить окно scrcpy", command=self._start_selected_single)
        self.menu.add_command(label="⏹ Закрыть окно scrcpy", command=self._stop_selected_single)
        self.menu.add_command(label="🔄 Повторить запуск", command=self._retry_selected_single)
        self.menu.add_separator()
        self.menu.add_command(label="📋 Скопировать серийный номер", command=self._copy_serial)

        # Панель действий для выбранной строки
        row_actions = ttk.Frame(parent, padding="0 4 0 4")
        row_actions.pack(fill=tk.X)

        self.btn_single_start = ttk.Button(
            row_actions,
            text="Открыть окно",
            command=self._start_selected_single,
        )
        self.btn_single_start.pack(side=tk.LEFT, padx=(0, 6))

        self.btn_single_stop = ttk.Button(
            row_actions,
            text="Закрыть окно",
            command=self._stop_selected_single,
        )
        self.btn_single_stop.pack(side=tk.LEFT, padx=6)

        hint_label = ttk.Label(
            row_actions,
            text="Двойной клик открывает или закрывает окно scrcpy",
            style="Status.TLabel",
        )
        hint_label.pack(side=tk.RIGHT, padx=6)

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

    def _update_binary_status_labels(self) -> None:
        """Обновляет индикаторы наличия утилит adb и scrcpy."""
        adb = self.controller.adb_info
        if adb.found:
            self.adb_status_label.config(
                text="● ADB",
                style="Success.TLabel",
            )
        else:
            self.adb_status_label.config(
                text="● ADB не найден",
                style="Warning.TLabel",
            )

        scrcpy = self.controller.scrcpy_info
        if scrcpy.found:
            self.scrcpy_status_label.config(
                text="● scrcpy",
                style="Success.TLabel",
            )
        else:
            self.scrcpy_status_label.config(
                text="● scrcpy не найден",
                style="Warning.TLabel",
            )

    def trigger_refresh(self) -> None:
        """Инициирует неблокирующее фоновое обновление списка устройств."""
        if self._is_closing:
            return
        try:
            if hasattr(self.root, "winfo_exists") and not self.root.winfo_exists():
                return
            if time.time() >= getattr(self, "_feedback_expires_at", 0.0) or not getattr(self, "_feedback_message", None):
                self.status_msg_label.config(text="Обновление списка устройств...", style="Status.TLabel")
        except Exception:
            pass

        device_q = self._device_queue

        # Коллбеки выполняются в фоновом потоке AdbRefreshWorker.
        # Они изолированы от вызовов Tk и НЕ захватывают ссылку на self (DesktopApp),
        # гарантируя отсутствие операций Tk и уничтожения объектов Tk в фоновом потоке.
        def on_success(devices: list[DeviceInfo]) -> None:
            device_q.put(("success", devices))

        def on_error(err: str) -> None:
            device_q.put(("error", err))

        self.controller.refresh_devices_async(on_success=on_success, on_error=on_error)

    def _poll_device_queue(self) -> None:
        """Опрашивает очередь обновлений устройств ADB строго в главном потоке Tk."""
        if self._is_closing:
            return

        try:
            while not self._device_queue.empty():
                item = self._device_queue.get_nowait()
                if self._is_closing:
                    continue
                msg_type, payload = item
                if msg_type == "success":
                    self._render_devices(payload)
                elif msg_type == "error":
                    self._show_refresh_error(payload)
        except queue.Empty:
            pass
        except Exception:
            logger.exception("Исключение при опросе очереди устройств ADB")
        finally:
            if not self._is_closing:
                try:
                    if hasattr(self.root, "winfo_exists") and self.root.winfo_exists():
                        self._device_poll_timer = self.root.after(100, self._poll_device_queue)
                except Exception:
                    pass

    def _render_devices(self, devices: list[DeviceInfo], *, error: str | None = None) -> None:
        """Отрисовывает полученный список устройств в таблице (вызывается в главном потоке)."""
        try:
            if self._is_closing or not self.root.winfo_exists():
                return
        except Exception:
            return

        diagnostics = summarize_usb_devices(devices)
        if diagnostics.status == "empty_list":
            summary = "USB · ADB пока не видит устройств"
        else:
            summary = (
                f"USB · Готовы {diagnostics.ready_count} · "
                f"Ждут авторизации {diagnostics.unauthorized_count} · "
                f"Офлайн {diagnostics.offline_count} · "
                f"Неоднозначные записи {diagnostics.ambiguous_count}"
            )
        self.usb_diagnostics_label.configure(text=summary, style="Status.TLabel")
        previous_battery_scopes = {
            serial: self._current_script_scope([serial])
            for serial, (_, measured_at) in self._phone_batteries.items()
            if measured_at
        }
        self._link_usb_devices = list(devices)
        self._usb_inventory_error = error
        self._usb_inventory_state = "error" if error is not None else "ok"
        if error is None:
            self.inspector_panel.sync_usb_connections(
                self._inspector_usb_connections(self.inspector_panel.target_serials())
            )
        self._sync_usb_setup()
        for serial, previous_scope in previous_battery_scopes.items():
            if (
                error is not None
                or self._phone_usb_state(serial) != "ready"
                or self._current_script_scope([serial]) != previous_scope
            ):
                self._phone_batteries[serial] = (self._phone_batteries[serial][0], 0.0)
        seen_at = datetime.now().strftime("%H:%M:%S")
        self.park_view.set_devices([
            DeviceRow(
                device_id=device.serial,
                name=self._local_device_names.get(device.serial, self._accepted_device_names.get(device.serial)),
                model=device.model_display,
                status=_CARD_USB_LABELS[self._phone_usb_state(device.serial)],
                last_seen=seen_at,
                usb_info=getattr(device, "usb_info", None),
                product=getattr(device, "product", None),
                device_code=getattr(device, "device_code", None),
                transport_id=getattr(device, "transport_id", None),
            )
            for device in devices
            if device.serial and not device.is_network and not is_network_serial(device.serial)
            and not device.serial.lower().startswith("emulator-")
        ])
        self._refresh_phone_card()
        self._update_park_inventory()
        # Если открыта форма подтверждения до старта, отслеживаем потерю готовности целями
        if self._readiness_poll_timer is None and hasattr(self, "scripts_view"):
            if self.scripts_view.is_scope_confirmed():
                scope = self._confirmed_script_scope
                if scope is None or self._current_script_scope(list(scope[0])) != scope:
                    self.scripts_view.confirm_scope(False, warning="USB-подключение изменилось. Подтвердите область заново.")
            for target in self.scripts_view.get_targets():
                serial = target["device_id"]
                reason = self._scenario_usb_blocker(serial)
                if reason is not None:
                    self.scripts_view.handle_target_lost_readiness(serial, reason)
        self._update_link_panel()
        self._sync_preview_devices()

        # Сохраняем текущее выделение
        selected_item = self.tree.selection()
        selected_serial = None
        if selected_item:
            item_data = self.tree.item(selected_item[0])
            if item_data.get("values"):
                selected_serial = str(item_data["values"][0])

        # Очищаем дерево
        for item in self.tree.get_children():
            self.tree.delete(item)

        usb_count = 0
        net_count = 0
        unauthorized_count = 0
        active_scrcpy_count = len(self.controller.scrcpy_manager.get_active_serials())

        # Удаляем из checked_serials те, что больше не подключены
        current_serials = {dev.serial for dev in devices}
        self.checked_serials = {s for s in self.checked_serials if s in current_serials}

        for dev in devices:
            if dev.is_network or is_network_serial(dev.serial):
                net_count += 1
            elif dev.usb_info:
                usb_count += 1

            if dev.state.lower() == "unauthorized":
                unauthorized_count += 1

            is_running = self.controller.scrcpy_manager.is_running(dev.serial)
            fb = self.launch_queue.get_feedback(dev.serial) if hasattr(self, "launch_queue") and self.launch_queue else None

            if is_running:
                scrcpy_status = "🟢 Запущен"
            elif hasattr(self, "launch_queue") and self.launch_queue and self.launch_queue.is_queued_or_launching(dev.serial):
                if fb and fb.state == "launching":
                    scrcpy_status = "🚀 Запуск…"
                else:
                    scrcpy_status = "⏳ В очереди"
            elif fb and fb.state == "failed":
                scrcpy_status = "❌ Сбой"
            else:
                scrcpy_status = "⚪ Остановлен"

            is_checked = dev.serial in self.checked_serials
            check_mark = "[✓]" if is_checked else "[ ]"

            item_id = self.tree.insert(
                "",
                tk.END,
                text=check_mark,
                values=(
                    dev.serial,
                    dev.model_display,
                    dev.connection_type,
                    dev.state_display,
                    scrcpy_status,
                ),
            )

            # Восстанавливаем выделение
            if dev.serial == selected_serial:
                self.tree.selection_set(item_id)

        # Обновляем сводку
        queued_count = len(self.launch_queue.get_queued_serials()) if hasattr(self, "launch_queue") and self.launch_queue else 0
        transports = f"USB: {usb_count}, по сети: {net_count}"
        other_count = len(devices) - usb_count - net_count
        if other_count:
            transports += f", прочие: {other_count}"
        summary_text = f"В списке ADB: {len(devices)} ({transports}) | Окон scrcpy: {active_scrcpy_count}"
        if queued_count > 0:
            summary_text += f" | В очереди: {queued_count}"
        self.summary_label.config(text=summary_text)

        if hasattr(self, "btn_retry_failed"):
            failed = self.launch_queue.get_failed_serials() if hasattr(self, "launch_queue") and self.launch_queue else []
            if failed:
                self.btn_retry_failed.config(state=tk.NORMAL, text=f"Повторить сбои ({len(failed)})")
            else:
                self.btn_retry_failed.config(state=tk.DISABLED, text="Повторить сбои")

        if time.time() < getattr(self, "_feedback_expires_at", 0.0) and getattr(self, "_feedback_message", None):
            self.status_msg_label.config(text=self._feedback_message, style=getattr(self, "_feedback_style", "Status.TLabel"))
        elif unauthorized_count > 0:
            self.status_msg_label.config(
                text=f"Ожидают разрешения USB: {unauthorized_count}",
                style="Warning.TLabel",
            )
        else:
            self.status_msg_label.config(text="Готово", style="Status.TLabel")

    def _show_refresh_error(self, err_text: str) -> None:
        """Отображает ошибку обновления устройств."""
        try:
            if self._is_closing or not self.root.winfo_exists():
                return
        except Exception:
            return
        self._pending_scrcpy.clear()
        self._render_devices([], error=err_text)
        summary = "USB · Ошибка чтения списка ADB" if self.controller.adb_info.found else "USB · ADB не найден"
        self.usb_diagnostics_label.configure(text=summary, style="Warning.TLabel")
        self.btn_retry_failed.configure(state=tk.DISABLED)
        self.status_msg_label.config(text=f"Ошибка: {err_text}", style="Warning.TLabel")

    def open_extra_screen(self, screen: ttk.Frame | tk.Frame) -> None:
        """Открывает экран из меню «Дополнительно» и делает его активным."""
        self.notebook.select(screen)
        self._on_preview_tab_changed(None)

    def show_park(self) -> None:
        """Переключается на вкладку «Парк» и скрывает дополнительные экраны."""
        self.notebook.select(self.park_view)
        self._on_preview_tab_changed(None)

    def _on_navigation_escape(self, event: tk.Event) -> str | None:
        if event.widget.winfo_toplevel() != self.root:
            return None
        selected = self.notebook.select()
        if selected == str(self.inspector_panel):
            self._close_inspector()
            return "break"
        if any(selected == str(tab) for tab in self._extra_tabs):
            self.show_park()
            return "break"
        return None

    def _on_preview_tab_changed(self, _event: tk.Event) -> None:
        selected_tab = self.notebook.select()
        previous_tab = self._active_notebook_tab
        if selected_tab == previous_tab:
            return
        self._active_notebook_tab = selected_tab
        for page, button in self._navigation_buttons.items():
            button.configure(style="Current.Nav.TButton" if page == selected_tab else "Nav.TButton")
        if previous_tab == str(self.inspector_panel):
            self._inspector_handoff = frozenset()
        if previous_tab == str(self.vault_view):
            self.vault_view.deactivate()
        for extra in self._extra_tabs:
            if str(extra) != selected_tab and self.notebook.tab(extra, "state") != "hidden":
                self.notebook.hide(extra)

        if selected_tab == str(self.park_view):
            self.park_view.reload_groups()
            self.park_view.set_names(self._accepted_device_names | self._local_device_names)
            self._refresh_phone_card()
            self._update_park_inventory()
            self.park_view.tree.focus_set()
        elif selected_tab == str(self.network_view):
            self.network_view.refresh()
        elif selected_tab == str(self.vault_view):
            self.vault_view.activate()
        elif selected_tab == str(self.tab_scripts):
            script_tab = self.tab_scripts.select()
            if script_tab == str(self.history_view):
                self._refresh_run_history()
                self.history_view.focus_set()
            elif script_tab == str(self.script_catalog_view):
                self.script_catalog_view.show_catalog()
            elif script_tab:
                self.tab_scripts.nametowidget(script_tab).focus_set()
        elif selected_tab:
            self.notebook.nametowidget(selected_tab).focus_set()
        self._sync_preview_devices()

    def _clear_preview_source(self, serial: str) -> None:
        if callable(getattr(self.preview_grid, "set_preview_source", None)):
            self.preview_grid.set_preview_source(serial, None)
        if hasattr(self, "_preview_sources"):
            self._preview_sources.pop(serial, None)

    def _recheck_preview_connections(self) -> None:
        usb_by_serial = {d.serial: d for d in self._link_usb_devices if getattr(d, "serial", None)}
        for serial in list(self._preview_connection_keys.keys()):
            dev = usb_by_serial.get(serial)
            if dev is None:
                self.preview_grid.set_preview(serial, None)
                self._clear_preview_source(serial)
                self._preview_connection_keys.pop(serial, None)
            else:
                conn_key = _device_connection_key(dev)
                if conn_key != self._preview_connection_keys[serial]:
                    self.preview_grid.set_preview(serial, None)
                    self._clear_preview_source(serial)
                    self._preview_connection_keys[serial] = conn_key

    def _handle_stale_preview_serials(self, stale: Sequence[str] | set[str]) -> None:
        usb_by_serial = {d.serial: d for d in self._link_usb_devices if getattr(d, "serial", None)}
        for serial in stale:
            dev = usb_by_serial.get(serial)
            if dev is None:
                # Физически отключено
                self.preview_grid.set_preview(serial, None)
                self._preview_connection_keys.pop(serial, None)
            else:
                conn_key = _device_connection_key(dev)
                last_key = self._preview_connection_keys.get(serial)
                if last_key is not None and last_key != conn_key:
                    # Реконнект с новым ключом соединения: старый кадр невалиден
                    self.preview_grid.set_preview(serial, None)
                    self._preview_connection_keys[serial] = conn_key
                else:
                    # Тот же ключ соединения (same connection paused card):
                    # сохраняем последний кадр, сбрасываем только источник
                    if last_key is None:
                        self._preview_connection_keys[serial] = conn_key
            self._clear_preview_source(serial)

    def _sync_preview_devices(self) -> None:
        if self._is_closing:
            return
        self._recheck_preview_connections()
        if self.notebook.select() != str(self.preview_grid):
            if self._preview_worker is not None:
                stale = self._preview_worker.update_devices([])
                self._handle_stale_preview_serials(stale)
            self._last_target_signature = None
            return

        adb = self.controller.adb_info
        scrcpy = self.controller.scrcpy_info
        paths = (
            (adb.path, scrcpy.path, scrcpy.version)
            if adb.found and adb.path else None
        )
        if self._preview_paths != paths:
            self._stop_preview_worker()
            for device in self._link_usb_devices:
                self.preview_grid.set_preview(device.serial, None)
                self._clear_preview_source(device.serial)
            if hasattr(self, "_preview_sources"):
                self._preview_sources.clear()
            self._preview_connection_keys.clear()
            if paths:
                self._preview_worker = PreviewFeed(*paths)
                self._preview_paths = paths
            self._last_target_signature = None
        self._sync_preview_scrcpy_windows()

        if callable(getattr(self.preview_grid, "preview_targets", None)):
            targets = list(self.preview_grid.preview_targets())
        else:
            targets = list(self._link_usb_devices)

        targets = [d for d in targets if not self._is_inspector_active_for_serial(d.serial)]
        target_sig = (
            tuple(
                (
                    d.serial,
                    getattr(d, "transport_id", None),
                    getattr(d, "usb_info", None),
                    getattr(d, "state", None),
                )
                for d in targets
            ),
            paths,
        )

        if self._preview_worker is not None and target_sig != self._last_target_signature:
            self._last_target_signature = target_sig
            stale = self._preview_worker.update_devices(targets)
            self._handle_stale_preview_serials(stale)

    def _stop_preview_worker(self) -> None:
        if self._preview_worker is not None:
            self._preview_worker.close()
            self._preview_worker = None
        self._preview_paths = None
        if hasattr(self, "_preview_sources"):
            self._preview_sources.clear()

    def _open_preview_devices(
        self,
        serials: list[str],
        *,
        ask_choice_fn: Callable[[int], bool | None] | None = None,
        skipped: str = "",
    ) -> None:
        if skipped:
            self._set_feedback(skipped, style="Warning.TLabel", duration=12.0)
        if not serials:
            return
        device_names = getattr(self, "_device_names", {})
        if len(serials) <= 3:
            devices_info = [(s, device_names.get(s)) for s in serials]
            self._open_inspector_devices(devices_info, return_tab=self.preview_grid)
            return

        # > 3 устройств: явно предлагаем выбор (без тихого урезания!)
        if ask_choice_fn is not None:
            choice = ask_choice_fn(len(serials))
        else:
            msg = (
                f"Доступно по USB: {len(serials)} устройств.\n\n"
                "Одновременно во встроенный экран можно поместить до 3 устройств бок о бок.\n\n"
                "Открыть все выбранные устройства в отдельных окнах?\n"
                "• Нажмите «Да», чтобы открыть все в отдельных окнах.\n"
                "• Нажмите «Нет», чтобы скорректировать выбор в Парке."
            )
            if skipped:
                msg = f"{skipped}\n\n{msg}"
            choice = messagebox.askyesno(
                "Открытие экранов",
                msg,
                parent=self.root,
            )

        if choice:  # «Да» -> Открыть в отдельных окнах
            self._open_devices_in_separate_windows(serials)
        else:
            # «Нет» -> Скорректировать выборку (остаёмся в Парке, без урезания!)
            self._set_feedback(
                f"Выбрано {len(serials)} устройств. Выберите до 3 устройств для встроенного режима или откройте их в отдельных окнах.",
                duration=4.0,
            )

    def _open_devices_in_separate_windows(self, serials: list[str]) -> None:
        """Передаёт выбранные в «Парке» устройства фоновой очереди scrcpy."""
        if not serials:
            return

        manager = getattr(self.controller, "scrcpy_manager", None)
        if not manager or not self.controller.scrcpy_info.found:
            messagebox.showwarning(
                "scrcpy недоступен",
                "scrcpy не найден. Проверьте пути к утилитам.",
                parent=self.root,
            )
            return

        if getattr(self, "launch_queue", None) is None:
            messagebox.showwarning(
                "Очередь запуска недоступна",
                "Не удалось поставить окна scrcpy в очередь. Перезапустите DroidHub.",
                parent=self.root,
            )
            return

        device_names = getattr(self, "_device_names", {})
        titles = {serial: device_names.get(serial) or serial for serial in serials}
        self._launch_scrcpy(serials, titles=titles, extra_args=["--stay-awake"])

    def _open_script_by_id(self, script_id: str) -> None:
        """Переход на нужный сценарий по его идентификатору из каталога."""
        scenario = FULL_DIAGNOSTICS if script_id in _LEGACY_DIAGNOSTICS else script_id
        if scenario not in SCENARIOS:
            logger.warning("Неизвестный сценарий: %s", script_id)
            return
        if str(self.scripts_view) in self.tab_scripts.tabs():
            if self._readiness_poll_timer is None:
                self.scripts_view.select_scenario(scenario)
            title = self.tab_scripts.tab(self.scripts_view, "text") if self._readiness_poll_timer is not None else SCENARIOS[scenario].title
            self._show_script_workspace(self.scripts_view, title)
        else:
            serials, excluded = self.park_view.get_launch_targets_and_excluded()
            self._open_scripts(serials, excluded, scenario=scenario)

    def show_script_catalog(self) -> None:
        """Показывает каталог скриптов во вкладке «Скрипты»."""
        if hasattr(self, "script_catalog_view"):
            self.tab_scripts.select(self.script_catalog_view)
            self.notebook.select(self.tab_scripts)
            self.script_catalog_view.show_catalog()

    def _update_park_inventory(self) -> None:
        """Объединяет USB и Hub устройства в инвентарь ParkDevice и обновляет PreviewGrid."""
        mapping: dict[str, str] = {}
        if self._link_service is not None and self._link_service.registry is not None:
            try:
                mapping = {
                    link.hub_id: link.serial for link in self._link_service.registry.list()
                    if not is_network_serial(link.serial)
                }
            except (DeviceLinkError, OSError, sqlite3.Error):
                logger.warning("Не удалось прочитать сохранённые соответствия USB и Hub")

        usb_devices = [device for device in self._link_usb_devices if self.preview_grid._is_usb_device(device)]
        inventory = build_park_inventory(
            usb_devices,
            self._link_hub_devices,
            hub_to_usb=mapping,
            hub_stale=self._link_hub_stale,
        )
        self.preview_grid.set_inventory(inventory, usb_devices)
        self._refresh_phone_card()

    def _phone_usb_state(self, serial: str) -> str:
        devices = [device for device in self._link_usb_devices if device.serial == serial]
        status = assess_usb_setup(
            adb_available=True, inventory_state="ok", devices=devices,
        )["status"]
        return {"empty": "disconnected", "unavailable": "unverified"}.get(status, status)

    def _scenario_usb_blocker(self, serial: str) -> str | None:
        if not self.controller.adb_info.found:
            return _CARD_REASONS["ADB_MISSING"]
        if self._usb_inventory_state == "pending":
            return "Дождитесь обновления списка USB-устройств."
        if self._usb_inventory_state == "error":
            return "Не удалось получить список устройств ADB. Обновите список."
        status = self._phone_usb_state(serial)
        if status != "ready":
            return _SCENARIO_USB_REASONS[status]
        transport = next(device.transport_id for device in self._link_usb_devices if device.serial == serial)
        if not is_transport_id(transport):
            return "ADB не выдал идентификатор USB-сессии. Переподключите телефон."
        if has_transport_conflict(self._link_usb_devices, transport):
            return "ADB выдал один идентификатор сессии нескольким устройствам. Обновите список."
        return None

    def _phone_hub_state(self, serial: str) -> str:
        item = self.preview_grid.inventory_device(serial)
        if item is not None and item.hub_id is not None:
            if item.hub_stale:
                return "stale"
            return "available" if item.hub_online else "unavailable"
        service = self._link_service
        if service is None or service.registry is None:
            return "unavailable"
        try:
            hub_id = next((link.hub_id for link in service.registry.list() if link.serial == serial), None)
        except (DeviceLinkError, OSError, sqlite3.Error):
            return "unavailable"
        if hub_id is None:
            return "unlinked"
        return "unavailable"

    def _refresh_phone_card(self, _event: tk.Event | None = None) -> None:
        selection = self.park_view.tree.selection()
        row = self.park_view.get_device(selection[0]) if selection else None
        if row is None:
            self.phone_card.set_phone(None)
            return
        serial = row.device_id
        level, measured_at = self._phone_batteries.get(serial, (None, 0.0))
        busy = any(
            target["device_id"] == serial and target["status"] in {"queued", "running"}
            for target in (self._readiness_run or {}).get("targets", [])
        )
        state = describe_phone_state(
            usb_state=self._phone_usb_state(serial), hub_state=self._phone_hub_state(serial),
            adb_available=self.controller.adb_info.found, scrcpy_available=self.controller.scrcpy_info.found,
            battery=level, battery_stale=level is not None and (
                measured_at == 0 or time.monotonic() - measured_at >= PHONE_BATTERY_FRESH_SECONDS
            ),
            busy=busy,
        )
        state["can_configure_network"] = state["usb_state"] == "ready" and self.controller.adb_info.found
        state["usb_state"] = _CARD_USB_LABELS[state["usb_state"]]
        state["hub_state"] = _CARD_HUB_LABELS[state["hub_state"]]
        state["reason"] = _CARD_REASONS.get(state["reason"])
        blocker = self._scenario_usb_blocker(serial)
        if blocker is not None:
            state.update(can_check=False, reason=blocker)
        item = self.preview_grid.inventory_device(serial)
        if item is not None and item.usb_serial is None:
            state.update(battery=item.battery, battery_stale=item.hub_stale)
        try:
            groups = self._device_groups.list_groups()
        except DeviceGroupError:
            groups = {}
        snapshot = dict(
            state, device_id=serial, name=row.name or row.model, model=row.model,
            adb_available=self.controller.adb_info.found, scrcpy_available=self.controller.scrcpy_info.found,
            last_seen=row.last_seen, groups=[name for name, members in groups.items() if serial in members],
        )
        if snapshot != self.phone_card.get_phone():
            self.phone_card.set_phone(snapshot)

    def _check_phone_from_card(self, serial: str) -> None:
        self._refresh_phone_card()
        if self.phone_card.get_device_id() == serial and self.phone_card.is_check_enabled():
            self._open_scripts([serial], excluded=[])

    def _open_screen_from_card(self, serial: str) -> None:
        self._refresh_phone_card()
        if self.phone_card.get_device_id() == serial and self.phone_card.is_open_screen_enabled():
            self._open_park_screen(serial)

    def _open_network_from_card(self, serial: str) -> None:
        self.network_view.refresh()
        self.network_view.select_phone(serial)
        self.notebook.select(self.network_view)
        self._on_preview_tab_changed(None)

    def _show_phone_diagnostics(self, serial: str) -> None:
        self._preview_support_report(parent=self.root, serial=serial)

    def _rename_phone(self, serial: str) -> None:
        alias = simpledialog.askstring(
            "Имя телефона", "Локальное имя (до 60 символов). Пустое поле сбрасывает имя.",
            initialvalue=self._local_device_names.get(serial, ""), parent=self.root,
        )
        if alias is None:
            return
        try:
            self._device_aliases.set_alias(serial, alias.strip() or None)
            self._local_device_names = self._device_aliases.list_aliases()
        except ValueError:
            messagebox.showerror("Имя телефона", "Проверьте длину и символы имени.", parent=self.root)
            return
        except (DeviceAliasError, OSError):
            messagebox.showerror("Имя телефона", "Не удалось сохранить локальное имя.", parent=self.root)
            return
        self._sync_display_names()

    def _open_park_screen(self, serial: str) -> None:
        device = self.controller.get_device(serial)
        if device is None or not is_valid_usb_device(device):
            messagebox.showwarning(
                "Экран телефона", "Проверьте USB-подключение и авторизацию телефона.", parent=self.root,
            )
            return
        self._open_inspector_devices(
            [(serial, self._local_device_names.get(serial, self._accepted_device_names.get(serial)))],
            return_tab=self.park_view,
        )

    def _open_scripts(
        self, serials: list[str], excluded: list[dict[str, Any]] | None = None, *, scenario: str = FULL_DIAGNOSTICS,
    ) -> None:
        if excluded is None and hasattr(self, "park_view"):
            excluded = self.park_view.get_last_excluded_targets()
        self._sync_script_targets(serials, excluded=excluded)
        if self._readiness_poll_timer is not None:
            self.notebook.select(self.tab_scripts)
            self.tab_scripts.select(self.scripts_view)
            return
        self.scripts_view.select_scenario(scenario)
        self._show_script_workspace(self.scripts_view, SCENARIOS[scenario].title)

    def _show_script_workspace(self, workspace: ttk.Frame, title: str) -> None:
        if str(workspace) not in self.tab_scripts.tabs():
            self.tab_scripts.add(workspace, text=title)
        else:
            self.tab_scripts.tab(workspace, text=title)
        self.tab_scripts.select(workspace)
        self.notebook.select(self.tab_scripts)
        workspace.focus_set()

    def _on_script_tab_changed(self, _event: tk.Event) -> None:
        selected = self.tab_scripts.select()
        if selected == str(self.history_view):
            self._refresh_run_history()

    def _choose_diagnostic_phones(self) -> None:
        dialog = tk.Toplevel(self.root)
        dialog.title("Телефоны для диагностики")
        dialog.transient(self.root)
        self._open_dialogs.append(dialog)
        dialog.bind("<Destroy>", lambda event: self._on_dialog_destroy(event, dialog))
        phones = []
        for device in self._link_usb_devices:
            serial = device.serial
            if self._scenario_usb_blocker(serial) is not None:
                continue
            row = self.preview_grid.get_device(serial)
            label = (row.name or row.model or serial) if row else serial
            phones.append((serial, f"{label} · {serial}" if label != serial else serial))

        def apply(targets: list[str]) -> None:
            self._sync_script_targets(targets)
            dialog.destroy()

        picker = DiagnosticPhonePicker(
            dialog, phones,
            selected_ids=[row["device_id"] for row in self.scripts_view.get_targets()],
            on_apply=apply,
            on_cancel=dialog.destroy,
            padding=10,
        )
        picker.pack(fill=tk.BOTH, expand=True)
        dialog.bind("<Escape>", lambda _event: picker.cancel())

    def _refresh_run_history(self) -> None:
        self._load_run_history_page()

    def _load_more_run_history(self) -> None:
        if self._history_rows:
            last = self._history_rows[-1]
            self._load_run_history_page((last["created_at"], last["run_id"]))

    def _load_run_history_page(self, before: tuple[int, str] | None = None) -> None:
        try:
            rows = list_runs(self._readiness_journal_path(), limit=HISTORY_PAGE_SIZE + 1, before=before)
        except RunHistoryError as exc:
            self.history_view.set_error(str(exc))
            return
        if before is None:
            self._history_rows = []
        self._history_rows.extend(rows[:HISTORY_PAGE_SIZE])
        self.history_view.set_runs(self._history_rows, has_more=len(rows) > HISTORY_PAGE_SIZE)

    def _open_saved_run(self, run_id: str) -> None:
        if self._readiness_start is not None:
            self.history_view.set_error("Дождитесь записи запуска в журнал.")
            return
        try:
            report = read_run(self._readiness_journal_path(), run_id)
        except (RunHistoryError, OSError, RuntimeError, sqlite3.Error) as exc:
            self.history_view.set_error(str(exc))
            return
        if report is None:
            self.history_view.set_error("Сохранённый запуск не найден.")
            return
        self._stop_readiness_poll()
        self._readiness_run = report
        self.scripts_view.set_run(report)
        scenario = report["scenario"]
        catalog_id = FULL_DIAGNOSTICS if scenario in _LEGACY_DIAGNOSTICS or scenario not in SCENARIOS else scenario
        self.scripts_view.select_scenario(catalog_id)
        self._show_script_workspace(self.scripts_view, SCENARIOS[catalog_id].title)
        if report["status"] in {"queued", "running"} and scenario in SCENARIOS:
            self._poll_readiness(run_id)

    def _stop_readiness_poll(self) -> None:
        if self._readiness_poll_timer is not None:
            self.root.after_cancel(self._readiness_poll_timer)
            self._readiness_poll_timer = None

    def _new_readiness_run(self) -> None:
        if self._readiness_start is not None:
            return
        self._stop_readiness_poll()
        self._readiness_run = None
        self._confirmed_script_scope = None
        self._confirmed_script_exclusions = []
        self.scripts_view.confirm_scope(False)
        self.scripts_view.set_run(None)
        self._refresh_phone_card()
        self.show_script_catalog()

    @staticmethod
    def _readiness_journal_path():
        return get_default_storage_dir() / "script-runs.sqlite3"

    def _sync_script_targets(
        self, serials: list[str], excluded: list[dict[str, Any]] | None = None,
    ) -> None:
        if self._readiness_poll_timer is not None:
            return
        rows = {row.device_id: row for row in self.park_view.all_devices()}
        ready_ids = set()
        excluded_rows = list(excluded or ())
        for serial in serials:
            row = rows.get(serial)
            reason = self._scenario_usb_blocker(serial)
            if reason is None and row is not None:
                ready_ids.add(serial)
            else:
                excluded_rows.append({
                    "device_id": serial,
                    "name": (row.name or row.model or serial) if row is not None else serial,
                    "reason": reason or "Телефон отсутствует в списке устройств.",
                })
        self.scripts_view.set_targets(
            [row for serial, row in rows.items() if serial in ready_ids], excluded=excluded_rows,
        )

    def _current_script_scope(self, serials: list[str]) -> tuple[dict[str, str], str | None] | None:
        if not serials or any(self._scenario_usb_blocker(serial) is not None for serial in serials):
            return None
        connections = self._inspector_usb_connections(serials)
        ready = {
            serial: transport for serial, (status, transport, _) in connections.items()
            if status == "ready" and transport is not None
        }
        try:
            bindings = validate_transport_ids(serials, ready)
        except ValueError:
            return None
        instances = {instance for _, _, instance in connections.values()}
        if bindings is None or len(instances) != 1:
            return None
        return bindings, instances.pop()

    def _confirm_script_scope(self, serials: list[str]) -> str | None:
        self._confirmed_script_scope = self._current_script_scope(serials)
        if self._confirmed_script_scope is None:
            for serial in serials:
                reason = self._scenario_usb_blocker(serial)
                if reason is not None:
                    return f"{serial} — {reason}"
            return "Сессии целей относятся к разным экземплярам ADB. Обновите список телефонов."
        self._confirmed_script_exclusions = [
            {"device_id": row["device_id"], "reason": row["reason"]}
            for row in self.scripts_view.get_excluded_targets()
        ]
        return None

    def _start_usb_scenario(
        self, serials: list[str], *, scenario: str, parent_run_id: str | None = None,
        transport_ids: dict[str, str] | None = None, adb_server_instance: str | None = None, **params,
    ) -> None:
        if self._readiness_poll_timer is not None:
            return
        scope = (transport_ids, adb_server_instance) if transport_ids is not None else None
        excluded = []
        if parent_run_id is None and self.scripts_view.is_scope_confirmed():
            scope = self._confirmed_script_scope
            excluded = self._confirmed_script_exclusions
        if scope is None or scope != self._current_script_scope(serials):
            self.scripts_view.confirm_scope(False, warning="Подтвердите область запуска с текущими USB-подключениями.")
            return
        bindings, instance = scope
        plan = {"route": "usb", "excluded": excluded}
        if instance is not None:
            plan["adb_server_instance"] = instance
        adb = self.controller.adb_info
        self._readiness_start = self._scenario_launch_worker.submit(
            start_run, self._readiness_journal_path(), serials,
            scenario=scenario, request_id=uuid4().hex, parent_run_id=parent_run_id,
            adb_path=adb.path if adb.found else None, transport_ids=bindings,
            execution_plan=plan, **params,
        )
        self._confirmed_script_scope = None
        self._confirmed_script_exclusions = []
        self.scripts_view.confirm_scope(False)
        self.scripts_view.set_launch_pending(True)
        self._finish_readiness_start()

    def _finish_readiness_start(self) -> None:
        self._readiness_poll_timer = None
        future = self._readiness_start
        if self._is_closing or future is None:
            return
        if not future.done():
            self._readiness_poll_timer = self.root.after(75, self._finish_readiness_start)
            return
        self._readiness_start = None
        self.scripts_view.set_launch_pending(False)
        try:
            run_id = future.result()
        except (OSError, sqlite3.Error, ValueError, RuntimeError) as exc:
            self._show_readiness_error(exc)
            return
        self._poll_readiness(run_id)

    def _show_readiness_error(self, error: Exception) -> None:
        messagebox.showerror("Сценарии USB", str(error), parent=self.root)

    def _poll_readiness(self, run_id: str) -> None:
        self._readiness_poll_timer = None
        if self._is_closing:
            return
        try:
            snapshot = read_run(self._readiness_journal_path(), run_id)
        except (OSError, RunHistoryError, RuntimeError, sqlite3.Error) as exc:
            self._readiness_run = None
            self.scripts_view.set_run(None)
            self._refresh_phone_card()
            self._show_readiness_error(exc)
            return
        if snapshot != self._readiness_run:
            previous_targets = {
                target["device_id"]: target for target in (self._readiness_run or {}).get("targets", [])
            }
            bindings = (snapshot or {}).get("transport_ids") or {}
            instance = ((snapshot or {}).get("execution_plan") or {}).get("adb_server_instance")
            for target in (snapshot or {}).get("targets", []):
                serial = target["device_id"]
                level = (target.get("result") or {}).get("battery")
                if target != previous_targets.get(serial) and type(level) is int and 0 <= level <= 100:
                    transport = bindings.get(serial)
                    matches = (
                        self._usb_inventory_state == "ok" and transport is not None
                        and self._current_script_scope([serial]) == ({serial: transport}, instance)
                    )
                    measured_at = time.monotonic() if matches else 0.0
                    self._phone_batteries[serial] = (level, measured_at)
            self._readiness_run = snapshot
            self.scripts_view.set_run(snapshot)
            self._refresh_phone_card()
        if snapshot and snapshot["status"] in {"queued", "running"}:
            self._readiness_poll_timer = self.root.after(125, self._poll_readiness, run_id)

    def _cancel_readiness(self) -> None:
        if self._readiness_run:
            try:
                cancel_run(self._readiness_journal_path(), self._readiness_run["run_id"])
            except (OSError, RunHistoryError, RuntimeError, sqlite3.Error) as exc:
                self._show_readiness_error(exc)

    def _retry_readiness(self, serial: str) -> None:
        run = self._readiness_run
        if not run or self._readiness_poll_timer is not None:
            return
        for target in run["targets"]:
            if target["device_id"] == serial and target["status"] in {"failed", "cancelled"}:
                if (target.get("result") or {}).get("safe_retry") is True:
                    definition = SCENARIOS.get(run.get("scenario"))
                    if definition is None or run.get("scenario_version", definition.version) != definition.version:
                        self._show_readiness_error(ValueError("Версия сохранённого сценария недоступна."))
                        return
                    original = run.get("transport_ids", {}).get(serial)
                    self._start_usb_scenario(
                        [serial], scenario=definition.id, parent_run_id=run["run_id"],
                        transport_ids={serial: original} if original else None,
                        adb_server_instance=(run.get("execution_plan") or {}).get("adb_server_instance"),
                        **run["params"],
                    )
                return

    def _open_inspector_devices(
        self, devices: list[tuple[str, str | None]], *, return_tab: ttk.Frame
    ) -> None:
        blocked: list[str] = []
        allowed: list[tuple[str, str | None]] = []
        mgr = getattr(self.controller, "scrcpy_manager", None)
        for serial, name in devices:
            is_pending = bool(
                self.launch_queue is not None and self.launch_queue.is_queued_or_launching(serial)
            )
            is_live = bool(mgr is not None and mgr.is_running(serial))
            if is_pending or is_live:
                blocked.append(serial)
            else:
                allowed.append((serial, name))

        if blocked:
            self._set_feedback(
                f"Нельзя открыть инспектор: для {', '.join(blocked)} уже запущен или ожидает внешний scrcpy.",
                style="Warning.TLabel",
                duration=6.0,
            )
        if not allowed:
            return

        self._inspector_return_tab = return_tab
        handoff = frozenset(serial for serial, _ in allowed)
        self._inspector_handoff = handoff
        self.notebook.select(self.inspector_panel)
        self._on_preview_tab_changed(None)
        deadline = time.monotonic() + 5

        def open_after_preview() -> None:
            if self._is_closing or self._inspector_handoff is not handoff:
                return
            if any(self._is_video_active_for_serial(serial) for serial in handoff):
                if time.monotonic() < deadline:
                    self.root.after(50, open_after_preview)
                    return
                self._close_inspector()
                self._set_feedback("Предпросмотр ещё удерживает экран. Повторите открытие.", style="Warning.TLabel")
                return
            try:
                current = (
                    self._inspector_usb_connections(handoff)
                    if self._usb_inventory_state == "ok"
                    else dict.fromkeys(handoff, ("unverified", None, None))
                )
                self.inspector_panel.set_devices(allowed, usb_connections=current)
            finally:
                self._inspector_handoff = frozenset()

        open_after_preview()

    def _inspector_usb_connections(
        self, serials: Iterable[str],
    ) -> dict[str, InspectorUSBConnection]:
        devices = {device.serial: device for device in self._link_usb_devices}
        connections = {}
        for serial in serials:
            status = self._phone_usb_state(serial)
            device = devices.get(serial)
            transport = device.transport_id if device is not None else None
            instance = device.adb_server_instance if device is not None else None
            if not is_transport_id(transport):
                transport = None
                if status == "ready" and instance is not None:
                    status = "unverified"
            elif status == "ready" and has_transport_conflict(self._link_usb_devices, transport):
                status = "ambiguous"
            connections[serial] = (status, transport, instance)
        return connections

    def _close_inspector(self) -> None:
        self._inspector_handoff = frozenset()
        self.inspector_panel.stop()
        self.notebook.select(getattr(self, "_inspector_return_tab", self.park_view))
        self._on_preview_tab_changed(None)

    def _open_gateway_lab(self) -> None:
        for dialog in self._open_dialogs:
            if isinstance(dialog, GatewayLabDialog):
                dialog.lift()
                return
        dialog = GatewayLabDialog(self.root)
        self._open_dialogs.append(dialog)
        dialog.bind("<Destroy>", lambda event: self._on_dialog_destroy(event, dialog), add="+")

    def _open_selected_usb_proxy_dialog(self, devices: list[DeviceInfo]) -> None:
        included = {device.serial for device in devices}
        excluded = tuple(sorted(set(self.preview_grid.selected_serials()) - included))
        self._open_usb_proxy_dialog(devices, excluded=excluded)

    def _open_usb_proxy_dialog(self, devices: list[DeviceInfo], excluded: tuple[str, ...] = ()) -> None:
        for dialog in self._open_dialogs:
            if isinstance(dialog, USBProxyDialog):
                dialog.lift()
                dialog.focus_set()
                return

        adb_path = self.controller.adb_info.path
        if not adb_path:
            messagebox.showwarning("HTTP-прокси Android", "ADB не найден.", parent=self.root)
            return

        targets = [(device.serial, device.model_display) for device in devices]
        serials = [serial for serial, _ in targets]
        adb = AdbClient(adb_path)
        profiles = NetworkProfiles(adb, get_default_storage_dir() / "network-profiles.sqlite3")
        run_action = partial(profiles.run, serials)
        window = USBProxyDialog(
            self.root, targets, run_action, excluded=excluded, profiles=profiles,
            read_network=partial(inspect_android_network, adb),
            verify_route=partial(verify_android_route, adb),
        )
        self._open_dialogs.append(window)
        window.bind("<Destroy>", lambda event: self._on_dialog_destroy(event, window), add="+")

    def _close_preview_devices(self, serials: list[str]) -> None:
        """Закрывает выбранные окна и отменяет их ожидающие запуски."""
        if self._is_closing or not serials:
            return

        requested = dict.fromkeys(serials)
        pending = [serial for serial in self._pending_scrcpy if serial not in requested]
        canceled = len(self._pending_scrcpy) - len(pending)
        self._pending_scrcpy = pending

        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            queue_canceled = self.launch_queue.cancel(list(requested.keys()))
            canceled = max(canceled, len(queue_canceled))

        active = self.controller.scrcpy_manager.get_active_serials()
        stopped = 0
        failures: list[str] = []
        for serial in requested:
            if serial not in active:
                continue
            ok, message = self.controller.stop_device_scrcpy(serial)
            if ok:
                stopped += 1
            else:
                failures.append(message)

        for serial in requested:
            self._clear_preview_source(serial)

        self._sync_preview_scrcpy_windows()
        if not (stopped or canceled or failures):
            return
        self.trigger_refresh()
        status = f"Закрыто окон scrcpy: {stopped}"
        if canceled:
            status += f" · Отменено запусков: {canceled}"
        if hasattr(self, "status_msg_label"):
            self.status_msg_label.config(text=status, style="Status.TLabel")
        self._set_feedback(status, duration=8.0)
        if failures:
            messagebox.showwarning("Остановка scrcpy", "\n".join(failures), parent=self.root)

    def _sync_preview_scrcpy_windows(self) -> None:
        serials = set(self._pending_scrcpy)
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            serials.update(self.launch_queue.get_queued_serials())
        serials.update(self.controller.scrcpy_manager.get_active_serials())
        if self._preview_worker is not None:
            self._preview_worker.set_scrcpy_windows(serials)
        self.preview_grid.set_closeable_serials(serials)

    def _poll_preview(self) -> None:
        if self._is_closing:
            return

        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            self._pending_scrcpy = self.launch_queue.get_queued_serials()
            all_fb = self.launch_queue.get_all_feedback()
            for s, item in all_fb.items():
                prev_state = self._previous_queue_feedback.get(s)
                if prev_state != item.state:
                    self._previous_queue_feedback[s] = item.state
                    dev = self.controller.get_device(s)
                    dev_name = dev.display_name if dev else s
                    if item.state == "success":
                        self._set_feedback(f"Запущено окно scrcpy для {dev_name}.", duration=8.0)
                    elif item.state == "failed":
                        err_msg = item.error or "Неизвестная ошибка"
                        self._set_feedback(f"Ошибка запуска {dev_name}: {err_msg}", style="Warning.TLabel", duration=12.0)
        elif self._pending_scrcpy:
            serials = set(self._pending_scrcpy)
            if self._preview_worker is None or not self._preview_worker.has_video_for(serials):
                pending, self._pending_scrcpy = self._pending_scrcpy, []
                self._start_scrcpy_windows(pending)

        if self._preview_worker is not None or self.notebook.select() == str(self.preview_grid):
            self._sync_preview_scrcpy_windows()

        if self.notebook.select() != str(self.preview_grid):
            if self._preview_worker is not None:
                self._preview_worker.drain()
            return

        self._recheck_preview_connections()
        if callable(getattr(self.preview_grid, "preview_targets", None)):
            targets = list(self.preview_grid.preview_targets())
        else:
            targets = list(self._link_usb_devices)

        target_sig = (
            tuple(
                (
                    d.serial,
                    getattr(d, "transport_id", None),
                    getattr(d, "usb_info", None),
                    getattr(d, "state", None),
                )
                for d in targets
            ),
            self._preview_paths,
        )
        if self._preview_worker is not None and target_sig != self._last_target_signature:
            self._last_target_signature = target_sig
            stale = self._preview_worker.update_devices(targets)
            self._handle_stale_preview_serials(stale)

        if self._preview_worker is not None:
            frames = self._preview_worker.drain()
            enrolled_by_serial = {d.serial: d for d in targets}
            for serial, png in frames.items():
                if serial in enrolled_by_serial:
                    self.preview_grid.set_preview(serial, png)
                    self._preview_connection_keys[serial] = _device_connection_key(enrolled_by_serial[serial])

            if callable(getattr(self.preview_grid, "set_preview_source", None)):
                for serial in enrolled_by_serial:
                    source = None
                    if callable(getattr(self._preview_worker, "source_for", None)):
                        source = self._preview_worker.source_for(serial)
                    if getattr(self, "_preview_sources", {}).get(serial) != source:
                        if not hasattr(self, "_preview_sources"):
                            self._preview_sources = {}
                        self._preview_sources[serial] = source
                        self.preview_grid.set_preview_source(serial, source)

    def _schedule_auto_refresh(self) -> None:
        """Планирует следующее автообновление через 3 секунды."""
        if not self._is_closing:
            try:
                if hasattr(self.root, "winfo_exists") and self.root.winfo_exists():
                    var = getattr(self, "auto_refresh_var", None)
                    if var is not None and getattr(var, "_tk", None) is not None:
                        if var.get():
                            self.trigger_refresh()
                    self._timer_id = self.root.after(3000, self._schedule_auto_refresh)
            except Exception:
                pass

    def _on_tree_click(self, event: tk.Event) -> None:
        """Обрабатывает клик мышью по таблице для переключения чекбокса."""
        region = self.tree.identify("region", event.x, event.y)
        if region == "tree":  # Клик по колонке с чекбоксом (#0)
            item_id = self.tree.identify_row(event.y)
            if item_id:
                self._toggle_check(item_id)

    def _on_tree_space(self, event: tk.Event) -> str:
        """Переключает чекбокс при нажатии клавиши Пробел."""
        selected = self.tree.selection()
        if selected:
            self._toggle_check(selected[0])
        return "break"

    def _toggle_check(self, item_id: str) -> None:
        """Инвертирует состояние чекбокса для строки таблицы."""
        values = self.tree.item(item_id, "values")
        if not values:
            return
        serial = str(values[0])
        if serial in self.checked_serials:
            self.checked_serials.remove(serial)
            self.tree.item(item_id, text="[ ]")
        else:
            self.checked_serials.add(serial)
            self.tree.item(item_id, text="[✓]")

    def _is_video_active_for_serial(self, serial: str) -> bool:
        worker = self._preview_worker
        return worker is not None and worker.has_video_for({serial})

    def _is_inspector_active_for_serial(self, serial: str) -> bool:
        panel = getattr(self, "inspector_panel", None)
        return serial in getattr(self, "_inspector_handoff", ()) or (
            panel is not None and panel.has_active_serial(serial)
        )

    def _get_device_title(self, serial: str) -> str | None:
        local_name = self._local_device_names.get(serial)
        if local_name:
            return local_name
        if hasattr(self, "_accepted_device_names") and serial in self._accepted_device_names:
            return self._accepted_device_names[serial]
        dev = self.controller.get_device(serial)
        if dev:
            return dev.model_display
        return None

    def _set_feedback(self, message: str, style: str = "Status.TLabel", duration: float = 6.0) -> None:
        self._feedback_message = message
        self._feedback_style = style
        self._feedback_expires_at = time.time() + duration
        try:
            if hasattr(self, "status_msg_label") and hasattr(self.root, "winfo_exists") and self.root.winfo_exists():
                self.status_msg_label.config(text=message, style=style)
        except Exception:
            pass

    def _on_tree_double_click(self, event: tk.Event) -> None:
        """Двойной клик запускает scrcpy (если не запущен) или закрывает его."""
        item_id = self.tree.identify_row(event.y)
        region = self.tree.identify_region(event.x, event.y)
        if not item_id or region == "heading":
            return

        values = self.tree.item(item_id, "values")
        if not values:
            return
        serial = str(values[0])
        if self.controller.scrcpy_manager.is_running(serial):
            self.controller.stop_device_scrcpy(serial)
            self._set_feedback(f"Окно scrcpy закрыто для '{serial}'.", duration=5.0)
        elif hasattr(self, "launch_queue") and self.launch_queue and self.launch_queue.is_queued_or_launching(serial):
            self.launch_queue.cancel([serial])
            self._set_feedback(f"Запуск отменен для '{serial}'.", duration=5.0)
        else:
            self._launch_scrcpy([serial])
        self._sync_preview_scrcpy_windows()
        self.trigger_refresh()

    def _on_context_menu(self, event: tk.Event) -> None:
        """Открывает контекстное меню по правому клику."""
        item_id = self.tree.identify_row(event.y)
        if item_id:
            self.tree.selection_set(item_id)
            self.menu.post(event.x_root, event.y_root)

    def _get_selected_serial(self) -> str | None:
        """Возвращает серийный номер выделенной строки."""
        selected = self.tree.selection()
        if not selected:
            return None
        values = self.tree.item(selected[0], "values")
        if values:
            return str(values[0])
        return None

    def _start_selected_single(self) -> None:
        """Запускает scrcpy для одного выделенного устройства."""
        serial = self._get_selected_serial()
        if not serial:
            messagebox.showinfo("Запуск scrcpy", "Выберите устройство в таблице.", parent=self.root)
            return
        self._launch_scrcpy([serial])

    def _stop_selected_single(self) -> None:
        """Останавливает scrcpy для одного выделенного устройства."""
        serial = self._get_selected_serial()
        if not serial:
            messagebox.showinfo("Остановка scrcpy", "Выберите устройство в таблице.", parent=self.root)
            return
        self._close_preview_devices([serial])

    def _retry_selected_single(self) -> None:
        """Повторяет запуск для выделенного устройства с ошибкой."""
        serial = self._get_selected_serial()
        if not serial:
            messagebox.showinfo("Повтор запуска", "Выберите устройство в таблице.", parent=self.root)
            return
        retried = self.retry_failed_scrcpy([serial])
        if not retried:
            self._launch_scrcpy([serial])

    def retry_failed_scrcpy(self, serials: list[str] | None = None) -> list[str]:
        """Повторяет запуск для устройств с ошибкой запуска."""
        if not hasattr(self, "launch_queue") or self.launch_queue is None:
            return []
        retried = self.launch_queue.retry_failed(serials)
        if retried:
            self._set_feedback(f"Повтор запуска для {len(retried)} устройств…", duration=8.0)
            self._sync_preview_scrcpy_windows()
            self.trigger_refresh()
        else:
            self._set_feedback("Нет устройств с ошибкой для повтора.", duration=4.0)
        return retried

    def _copy_serial(self) -> None:
        """Копирует серийный номер выделенного устройства в буфер обмена."""
        serial = self._get_selected_serial()
        if serial:
            self.root.clipboard_clear()
            self.root.clipboard_append(serial)
            self.status_msg_label.config(text=f"Скопировано: {serial}")

    def start_selected_usb(self) -> None:
        """Запускает окна scrcpy для всех отмеченных галочками USB-устройств."""
        serials_to_start: list[str] = []
        if self.checked_serials:
            serials_to_start = list(self.checked_serials)
        else:
            sel = self._get_selected_serial()
            if sel:
                serials_to_start = [sel]
            else:
                messagebox.showinfo(
                    "Запуск scrcpy",
                    "Отметьте галочками [✓] нужные USB-телефоны в таблице.",
                    parent=self.root,
                )
                return

        self._launch_scrcpy(serials_to_start)

    def _launch_scrcpy(
        self,
        serials: list[str],
        *,
        titles: dict[str, str] | None = None,
        extra_args: list[str] | None = None,
    ) -> None:
        """Добавляет выбранные устройства в неблокирующую фоновую очередь запуска."""
        if not serials:
            return

        eligible: list[str] = []
        network_skipped: list[str] = []
        inspector_skipped: list[str] = []

        for serial in serials:
            if is_network_serial(serial):
                network_skipped.append(serial)
                continue
            dev = self.controller.get_device(serial)
            if dev and dev.is_network:
                network_skipped.append(serial)
                continue
            if DesktopApp._is_inspector_active_for_serial(self, serial):
                inspector_skipped.append(serial)
                continue
            eligible.append(serial)

        skipped = []
        if network_skipped:
            skipped.append(f"пропущено сетевых устройств: {len(network_skipped)}")
        if inspector_skipped:
            skipped.append(f"Открыты в инспекторе: {', '.join(inspector_skipped)}")
        suffix = (" · " + " · ".join(skipped)) if skipped else ""
        if not eligible:
            self._set_feedback(
                "Нет телефонов для запуска." + suffix, style="Warning.TLabel", duration=6.0,
            )
            return

        if titles is None:
            titles = {s: title for s in eligible if (title := self._get_device_title(s))}

        enqueued: list[str] = []
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            if extra_args:
                enqueued = self.launch_queue.enqueue(eligible, titles=titles, extra_args=extra_args)
            else:
                enqueued = self.launch_queue.enqueue(eligible, titles=titles)
            self._pending_scrcpy = self.launch_queue.get_queued_serials()
        else:
            self._start_scrcpy_windows(eligible)
            return

        self._sync_preview_scrcpy_windows()

        if enqueued:
            msg = f"В очереди на запуск окон scrcpy: {len(enqueued)}"
            self._set_feedback(msg + suffix, duration=8.0)
        else:
            msg = "Выбранные устройства уже запущены или находятся в очереди."
            self._set_feedback(msg + suffix, duration=5.0)

        self.trigger_refresh()

    def _start_scrcpy_windows(self, serials: list[str]) -> None:
        started, msgs = self.controller.start_selected_usb_devices(serials)
        msg_text = "\n".join(msgs)
        if started > 0:
            self._set_feedback(f"Запущено окон scrcpy: {started}", duration=8.0)
        else:
            messagebox.showwarning("Результат запуска scrcpy", msg_text, parent=self.root)
        self.trigger_refresh()

    def stop_all_scrcpy(self) -> None:
        """Закрывает все активные окна scrcpy."""
        self._pending_scrcpy.clear()
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            self.launch_queue.cancel(self.launch_queue.get_queued_serials())
        stopped = self.controller.stop_all_scrcpy()
        self._set_feedback(f"Остановлено окон scrcpy: {stopped}", duration=6.0)
        for dev in self._link_usb_devices:
            self._clear_preview_source(dev.serial)
        self._sync_preview_scrcpy_windows()
        self.trigger_refresh()

    def _update_device_names(self, force_clear: bool = False) -> None:
        """Синхронизирует имена устройств с сервером для явных пар реестра."""
        if force_clear:
            self._accepted_device_names = {}
            self._sync_display_names()
            return

        names: dict[str, str] = {}
        if self._link_service is not None and self._link_service.registry is not None:
            try:
                links = self._link_service.registry.list()
            except Exception:
                links = []

            # Сопоставляем только с фактически принятыми именами сервера
            hub_names = {hdev.id: (hdev.name or hdev.id) for hdev in self._link_hub_devices}
            for link in links:
                if is_network_serial(link.serial):
                    continue
                dev = self.controller.get_device(link.serial)
                if dev and dev.is_network:
                    continue
                if link.hub_id in hub_names:
                    names[link.serial] = hub_names[link.hub_id]

        if names:
            self._accepted_device_names = names
        elif not self._link_hub_devices and self._links_url is not None:
            # Сохраняем имена при кратковременном сбое того же сервера
            pass
        else:
            self._accepted_device_names = {}

        self._sync_display_names()

    def _sync_display_names(self) -> None:
        self.park_view.set_names(self._local_device_names)
        self._update_park_inventory()

    def _on_dialog_destroy(self, event: tk.Event, dialog: tk.Toplevel) -> None:
        if event.widget is dialog and dialog in self._open_dialogs:
            self._open_dialogs.remove(dialog)

    def _usb_setup_snapshot(self) -> dict:
        return assess_usb_setup(
            adb_available=self.controller.adb_info.found,
            inventory_state=self._usb_inventory_state,
            devices=self._link_usb_devices,
        )

    def _sync_usb_setup(self) -> None:
        if self._usb_setup_view is not None:
            snapshot = self._usb_setup_snapshot()
            snapshot["error_message"] = self._usb_inventory_error
            self._usb_setup_view.set_status(snapshot)

    def _refresh_usb_setup(self) -> None:
        self._usb_inventory_state = "pending"
        self._usb_inventory_error = None
        self._sync_usb_setup()
        self.trigger_refresh()

    def show_usb_setup(self) -> None:
        if self._usb_setup_window is not None:
            self._usb_setup_window.lift()
            return
        dialog = tk.Toplevel(self.root)
        dialog.title("Подключить телефон")
        dialog.minsize(490, 320)
        dialog.transient(self.root)
        self._open_dialogs.append(dialog)
        self._usb_setup_window = dialog
        self._usb_setup_view = UsbSetupView(
            dialog, on_refresh=self._refresh_usb_setup, on_paths=self.show_paths_dialog,
            on_done=dialog.destroy, on_export=lambda: self._preview_support_report(parent=dialog),
        )
        self._usb_setup_view.pack(fill=tk.BOTH, expand=True)

        def destroyed(event: tk.Event) -> None:
            if event.widget is dialog:
                self._on_dialog_destroy(event, dialog)
                self._usb_setup_view = None
                self._usb_setup_window = None

        dialog.bind("<Destroy>", destroyed)
        dialog.bind("<Escape>", lambda _event: dialog.destroy())
        self._sync_usb_setup()
        self._usb_setup_view.focus_set()

    def _export_saved_run(self, run_id: str) -> None:
        try:
            report = read_saved_run(self._readiness_journal_path(), run_id)
        except RunHistoryError as exc:
            self.history_view.set_error(str(exc))
            return
        if report is None:
            self.history_view.set_error("Сохранённый запуск не найден.")
            return
        self._preview_support_report(parent=self.root, run=report)

    def _preview_support_report(
        self, *, parent: tk.Misc, run: dict | None = None, serial: str | None = None,
    ) -> None:
        versions = {"desktop": __version__}
        for name, info, prefix in (
            ("adb", self.controller.adb_info, "Android Debug Bridge version "),
            ("scrcpy", self.controller.scrcpy_info, "scrcpy "),
        ):
            if info.found:
                match = re.match(re.escape(prefix) + r"([0-9]{1,3}(?:\.[0-9]{1,3}){1,2})(?=\s|$)", info.version or "")
                if match:
                    versions[name] = match[1]
        try:
            setup = self._usb_setup_snapshot() if serial is None else assess_usb_setup(
                adb_available=self.controller.adb_info.found, inventory_state=self._usb_inventory_state,
                devices=[device for device in self._link_usb_devices if device.serial == serial],
            )
            report = build_support_report(setup=setup, versions=versions, run=run)
        except ValueError as exc:
            messagebox.showerror("Экспорт диагностики", str(exc), parent=parent)
            return

        dialog = tk.Toplevel(parent)
        dialog.title("Предпросмотр диагностики")
        dialog.transient(parent)
        dialog.minsize(480, 310)
        self._open_dialogs.append(dialog)
        dialog.bind("<Destroy>", lambda event: self._on_dialog_destroy(event, dialog))
        dialog.bind("<Escape>", lambda _event: dialog.destroy())
        content = ttk.Frame(dialog, padding=12)
        content.pack(fill=tk.BOTH, expand=True)
        buttons = ttk.Frame(content)
        buttons.pack(side=tk.BOTTOM, fill=tk.X, pady=(8, 0))
        scrollbar = ttk.Scrollbar(content, orient=tk.VERTICAL)
        scrollbar.pack(side=tk.RIGHT, fill=tk.Y)
        preview = tk.Text(
            content, width=64, height=18, font=theme.MONO_FONT,
            background=theme.RECESS, foreground=theme.TEXT, yscrollcommand=scrollbar.set,
        )
        scrollbar.configure(command=preview.yview)
        preview.insert("1.0", json.dumps(report, ensure_ascii=False, indent=2))
        preview.configure(state=tk.DISABLED)
        preview.pack(fill=tk.BOTH, expand=True)

        def save() -> None:
            target = filedialog.asksaveasfilename(
                parent=dialog, title="Сохранить диагностику", defaultextension=".zip",
                initialfile="DroidHub-diagnostics.zip", filetypes=[("ZIP", "*.zip")],
            )
            if not target:
                return
            try:
                write_support_archive(target, report)
            except (OSError, ValueError) as exc:
                messagebox.showerror("Экспорт диагностики", str(exc), parent=dialog)
                return
            dialog.destroy()
            self._set_feedback("Архив диагностики сохранён.")

        ttk.Button(buttons, text="Сохранить ZIP…", style="Primary.TButton", command=save).pack(side=tk.RIGHT)
        ttk.Button(buttons, text="Закрыть", command=dialog.destroy).pack(side=tk.RIGHT, padx=8)

    def show_help_dialog(self) -> None:
        """Показывает диалоговое окно со справкой по установке и настройке."""
        help_win = tk.Toplevel(self.root)
        self._open_dialogs.append(help_win)
        try:
            help_win.bind("<Destroy>", lambda event: self._on_dialog_destroy(event, help_win), add="+")
        except Exception:
            pass
        help_win.title("Справка: Установка ADB, scrcpy и настройка USB")
        help_win.geometry("740x540")
        help_win.minsize(600, 400)
        help_win.transient(self.root)

        frame = ttk.Frame(help_win, padding="10")
        frame.pack(fill=tk.BOTH, expand=True)

        txt = tk.Text(frame, wrap=tk.WORD, font=theme.MONO_FONT, padx=14, pady=12, relief=tk.FLAT, highlightthickness=0)
        scrollbar = ttk.Scrollbar(frame, orient=tk.VERTICAL, command=txt.yview)
        txt.configure(yscrollcommand=scrollbar.set)

        txt.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrollbar.pack(side=tk.RIGHT, fill=tk.Y)

        txt.insert("1.0", self.controller.get_instructions())
        txt.configure(state=tk.DISABLED)

        close_btn = ttk.Button(help_win, text="Закрыть", command=help_win.destroy)
        close_btn.pack(pady=8)

    def show_paths_dialog(self) -> None:
        """Диалог ручного указания путей к adb и scrcpy."""
        paths_win = tk.Toplevel(self.root)
        self._open_dialogs.append(paths_win)
        try:
            paths_win.bind("<Destroy>", lambda event: self._on_dialog_destroy(event, paths_win), add="+")
        except Exception:
            pass
        paths_win.title("Настройка путей к утилитам")
        paths_win.geometry("600x240")
        paths_win.resizable(False, False)
        paths_win.transient(self.root)

        frame = ttk.Frame(paths_win, padding="14")
        frame.pack(fill=tk.BOTH, expand=True)

        ttk.Label(frame, text="Путь к исполняемому файлу adb:").grid(row=0, column=0, sticky=tk.W, pady=4)
        adb_entry = ttk.Entry(frame, width=54)
        adb_entry.insert(0, self.controller.adb_info.path or "")
        adb_entry.grid(row=1, column=0, columnspan=2, sticky=tk.W, pady=(0, 10))

        ttk.Label(frame, text="Путь к исполняемому файлу scrcpy:").grid(row=2, column=0, sticky=tk.W, pady=4)
        scrcpy_entry = ttk.Entry(frame, width=54)
        scrcpy_entry.insert(0, self.controller.scrcpy_info.path or "")
        scrcpy_entry.grid(row=3, column=0, columnspan=2, sticky=tk.W, pady=(0, 14))

        def save_paths() -> None:
            adb_val = adb_entry.get().strip() or None
            scrcpy_val = scrcpy_entry.get().strip() or None
            self.controller.refresh_binaries(custom_adb=adb_val, custom_scrcpy=scrcpy_val)
            self._update_binary_status_labels()
            self.trigger_refresh()
            paths_win.destroy()

        btn_box = ttk.Frame(frame)
        btn_box.grid(row=4, column=0, columnspan=2, sticky=tk.E)

        ttk.Button(btn_box, text="Отмена", command=paths_win.destroy).pack(side=tk.RIGHT, padx=4)
        ttk.Button(btn_box, text="Сохранить и проверить", style="Primary.TButton", command=save_paths).pack(side=tk.RIGHT, padx=4)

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
                online_status = "🟢 Онлайн"
            else:
                offline_count += 1
                online_status = "⚪ Офлайн"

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

    def _cleanup_variable(self, var_name: str) -> None:
        """Безопасная очистка tkinter Variable в главном потоке до уничтожения Tk."""
        var = getattr(self, var_name, None)
        if var is not None:
            try:
                tk_inst = getattr(var, "_tk", None)
                if tk_inst is not None:
                    var_name = getattr(var, "_name", None)
                    if var_name:
                        try:
                            if tk_inst.getboolean(tk_inst.call("info", "exists", var_name)):
                                tk_inst.globalunsetvar(var_name)
                        except Exception:
                            pass
                    tcl_cmds = getattr(var, "_tclCommands", None)
                    if tcl_cmds:
                        for cmd in list(tcl_cmds):
                            try:
                                tk_inst.deletecommand(cmd)
                            except Exception:
                                pass
                        var._tclCommands = None
            except Exception:
                pass
            finally:
                # Обнуляем ссылку на _tk, чтобы dunder-метод Variable.__del__
                # никогда не выполнял вызовы в Tcl при сборке мусора в фоновых потоках или после тестов.
                try:
                    var._tk = None
                except Exception:
                    pass

    def _cleanup(self) -> None:
        """Внутренняя очистка ресурсов: отмена таймеров, очередей, диалогов и Tk переменных."""
        if getattr(self, "_cleaned_up", False):
            return
        self._cleaned_up = True
        self._is_closing = True
        self._hub_session = None
        self._hub_due_at = None
        self._hub_startup_token = None
        self._current_hub_request_id += 1
        self.controller.invalidate_hub_request()
        self._hub_settings_worker.shutdown(wait=False)
        self._bridge_stop.set()
        self._stop_preview_worker()
        inspector = getattr(self, "inspector_panel", None)
        if inspector is not None and inspector.winfo_exists():
            inspector.stop()

        # 1. Отмена запланированных after-таймеров
        for timer_attr in ("_timer_id", "_hub_poll_timer", "_device_poll_timer", "_readiness_poll_timer"):
            timer = getattr(self, timer_attr, None)
            if timer and self.root:
                try:
                    self.root.after_cancel(timer)
                except Exception:
                    pass
                setattr(self, timer_attr, None)

        self._scenario_launch_worker.shutdown(wait=False)

        # 2. Очистка очередей сообщений
        for q_attr in ("_hub_queue", "_device_queue"):
            q = getattr(self, q_attr, None)
            if q is not None:
                try:
                    while not q.empty():
                        q.get_nowait()
                except Exception:
                    pass

        # 3. Закрытие открытых дочерних диалоговых окон
        for dlg in list(getattr(self, "_open_dialogs", [])):
            try:
                if hasattr(dlg, "winfo_exists") and dlg.winfo_exists():
                    dlg.destroy()
            except Exception:
                pass
        if hasattr(self, "_open_dialogs"):
            self._open_dialogs.clear()

        # 4. Безопасная очистка tkinter Variable в главном потоке
        for var_name in ("auto_refresh_var", "_hub_url_var", "_hub_token_var", "hub_startup_var"):
            self._cleanup_variable(var_name)

        # 5. Остановка очереди запуска и контроллера
        if hasattr(self, "launch_queue") and self.launch_queue is not None:
            try:
                self.launch_queue.stop()
            except Exception:
                pass
        try:
            self.controller.shutdown()
        except Exception:
            pass

    def on_close(self) -> None:
        """Безопасное закрытие приложения с остановкой процессов scrcpy и фоновых задач."""
        for dialog in self._open_dialogs:
            if isinstance(dialog, USBProxyDialog) and dialog.is_writing:
                dialog.lift()
                return
        self._cleanup()
        try:
            if hasattr(self.root, "winfo_exists"):
                if self.root.winfo_exists():
                    self.root.destroy()
            elif hasattr(self.root, "destroy"):
                self.root.destroy()
        except Exception:
            pass
