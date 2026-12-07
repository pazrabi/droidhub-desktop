"""Главное окно DroidHub Desktop."""

from __future__ import annotations

import time
import tkinter as tk
from collections.abc import Callable
from pathlib import Path
from tkinter import ttk

from desktop import __version__, theme
from desktop.app_ui.hub import DEFAULT_HUB_URL as DEFAULT_HUB_URL
from desktop.app_ui.hub import HubSection
from desktop.app_ui.network import NetworkSection
from desktop.app_ui.phone import PhoneSection
from desktop.app_ui.scenarios import ScenarioSection
from desktop.app_ui.screens import ScreenSection
from desktop.app_ui.tools import ToolsSection
from desktop.app_ui.usb import USBSection
from desktop.app_ui.vault import VaultSection
from desktop.controller import AppController
from desktop.device_groups import DeviceGroupStore
from desktop.edit_shortcuts import install_edit_shortcuts
from desktop.hub_client import HubDevice
from desktop.hub_connection_settings import HubConnectionStore
from desktop.link_panel import DeviceLinkPanel
from desktop.link_storage import get_default_storage_dir
from desktop.preview_grid import PreviewGrid
from desktop.proxy_dialog import USBProxyDialog
from desktop.usb_setup_view import UsbSetupView


class DesktopApp(
    HubSection, ScenarioSection, ScreenSection, PhoneSection, ToolsSection, USBSection, NetworkSection, VaultSection,
):
    """Главное окно DroidHub и жизненный цикл его разделов."""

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

        # Флаги состояния и жизненного цикла
        self._is_closing = False
        self._cleaned_up = False

        # Открытые диалоговые окна
        self._open_dialogs: list[tk.Toplevel] = []

        self._init_usb()
        self._usb_setup_view: UsbSetupView | None = None
        self._usb_setup_window: tk.Toplevel | None = None
        self._init_scenarios()

        self._init_hub(hub_settings, hub_inventory)

        self._init_screens()

        self._feedback_message: str | None = None
        self._feedback_style: str = "Status.TLabel"
        self._feedback_expires_at: float = 0.0
        self._previous_queue_feedback: dict[str, str] = {}
        self._device_groups = DeviceGroupStore()
        self._init_phone_card(self._storage_dir() / "device-aliases.json")

        theme.install(self.root)
        install_edit_shortcuts(self.root)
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
        # 3-зонная компоновка в стиле Codex Dark:
        # 1) Левый вертикальный сайдбар (216px, #1F1F1F)
        # 2) Центральное рабочее пространство (#181818) + компактная строка статуса
        self._sidebar = tk.Frame(self.root, bg=theme.SIDEBAR, width=216)
        self._sidebar.pack_propagate(False)
        self._sidebar.pack(side=tk.LEFT, fill=tk.Y)
        tk.Frame(self.root, width=1, bg=theme.BORDER_SUBTLE).pack(side=tk.LEFT, fill=tk.Y)

        brand_row = tk.Frame(self._sidebar, bg=theme.SIDEBAR)
        brand_row.pack(fill=tk.X, padx=14, pady=(16, 14))
        mark = tk.Canvas(brand_row, width=26, height=26, background=theme.SIDEBAR, highlightthickness=0)
        theme.draw_mark(mark)
        mark.pack(side=tk.LEFT, padx=(0, 9))
        ttk.Label(brand_row, text="DroidHub", style="Sidebar.TLabel", font=theme.BRAND_FONT).pack(side=tk.LEFT)

        self.extra_menu_btn = ttk.Menubutton(brand_row, text="•••", style="Toolbar.TMenubutton")
        self.extra_menu_btn.pack(side=tk.RIGHT)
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
        self.extra_menu.add_separator()
        self.extra_menu.add_command(
            label="Список устройств (USB)…",
            command=lambda: self.open_extra_screen(self.tab_usb),
        )
        self.extra_menu.add_command(
            label="Удалённый сервер (Hub)…",
            command=lambda: self.open_extra_screen(self.tab_hub),
        )
        self.extra_menu.add_command(
            label="Привязки USB и Hub…",
            command=lambda: self.open_extra_screen(self.link_panel),
        )

        navigation = tk.Frame(self._sidebar, bg=theme.SIDEBAR)
        navigation.pack(fill=tk.X, padx=10)

        tools_section = tk.Frame(self._sidebar, bg=theme.SIDEBAR)
        tools_section.pack(side=tk.BOTTOM, fill=tk.X, padx=10, pady=(0, 12))
        tk.Frame(tools_section, height=1, bg=theme.BORDER_SUBTLE).pack(fill=tk.X, padx=4, pady=(0, 10))
        ttk.Label(tools_section, text="Инструменты", style="Sidebar.Dim.TLabel").pack(anchor=tk.W, padx=8, pady=(0, 4))

        self._sidebar_icons: dict[str, tk.PhotoImage] = {}
        for icon_name, label, cmd in (
            ("usb", "Настройка USB", self.show_usb_setup),
            ("paths", "Пути к утилитам", self.show_paths_dialog),
            ("gateway", "Шлюз стенда", self._open_gateway_lab),
            ("help", "Справка", self.show_help_dialog),
        ):
            icon = theme.draw_nav_icon(self.root, icon_name, theme.MUTED, size=15)
            self._sidebar_icons[f"tool_{icon_name}"] = icon
            btn = ttk.Button(
                tools_section,
                text=f"  {label}",
                image=icon,
                compound=tk.LEFT,
                style="Sidebar.Quiet.TButton",
                command=cmd,
            )
            btn.pack(fill=tk.X, pady=1)

        self._workspace = tk.Frame(self.root, bg=theme.BACKGROUND)
        self._workspace.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)

        bottom_frame = ttk.Frame(self._workspace, padding=(16, 5))
        bottom_frame.pack(fill=tk.X, side=tk.BOTTOM)
        tk.Frame(self._workspace, height=1, bg=theme.BORDER_SUBTLE).pack(fill=tk.X, side=tk.BOTTOM)

        self.version_label = ttk.Label(bottom_frame, text=__version__, style="Dim.TLabel")
        self.version_label.pack(side=tk.RIGHT)
        self.summary_label = ttk.Label(bottom_frame, text="Поиск устройств…", style="Status.TLabel")
        self.summary_label.pack(side=tk.LEFT)
        self.scrcpy_status_label = ttk.Label(bottom_frame, style="Status.TLabel")
        self.scrcpy_status_label.pack(side=tk.RIGHT, padx=(0, 14))
        self.adb_status_label = ttk.Label(bottom_frame, style="Status.TLabel")
        self.adb_status_label.pack(side=tk.RIGHT, padx=(0, 14))
        self.hub_indicator = ttk.Label(bottom_frame, text="○ Hub: отключён", style="Status.TLabel")
        self.status_msg_label = ttk.Label(bottom_frame, style="Status.TLabel")
        self.status_msg_label.pack(side=tk.RIGHT, padx=(8, 12))
        self._update_binary_status_labels()

        self.notebook = ttk.Notebook(self._workspace, style="Workspace.TNotebook")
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

        self._create_phone_card()

        self._create_scenario_widgets()

        self._create_vault_widgets()
        self._create_network_widgets(
            get_saved_proxy=self._choose_saved_http_proxy, get_saved_vless=self._choose_saved_vless_proxy,
        )
        self.notebook.add(self.network_view, text="Сеть")
        self.notebook.add(self.vault_view, text="Хранилище")

        self._create_inspector_widgets()

        self._navigation_buttons = {}
        self._nav_badges: dict[str, tk.Label] = {}
        for page, label, icon_name in (
            (self.park_view, "Парк", "park"),
            (self.tab_scripts, "Скрипты", "scripts"),
            (self.network_view, "Сеть", "network"),
            (self.vault_view, "Хранилище", "vault"),
            (self.inspector_panel, "Экран телефона", "phone"),
        ):
            icon_muted = theme.draw_nav_icon(self.root, icon_name, theme.MUTED, size=16)
            icon_active = theme.draw_nav_icon(self.root, icon_name, theme.TEXT, size=16)
            self._sidebar_icons[f"nav_{icon_name}_muted"] = icon_muted
            self._sidebar_icons[f"nav_{icon_name}_active"] = icon_active

            row = tk.Frame(navigation, bg=theme.SIDEBAR)
            row.pack(fill=tk.X, pady=2)
            button = ttk.Button(
                row,
                text=f"  {label}",
                image=icon_muted,
                compound=tk.LEFT,
                style="Sidebar.Nav.TButton",
                command=self._show_active_scenarios if page is self.tab_scripts else lambda tab=page: self.notebook.select(tab),
            )
            button._nav_icons = (icon_muted, icon_active)  # type: ignore[attr-defined]
            button.pack(fill=tk.X)
            button.bind("<Return>", lambda _event, control=button: control.invoke())
            self._navigation_buttons[str(page)] = button

            badge = tk.Label(
                row, text="", bg=theme.SIDEBAR, fg=theme.MUTED,
                font=theme.BADGE_FONT, padx=4, pady=0,
            )
            self._nav_badges[str(page)] = badge

        self._set_nav_active(str(self.park_view))

        # Внутренние скрытые вкладки (для совместимости со старыми хранилищами и тестами)
        self.tab_usb = ttk.Frame(self.notebook, padding=(0, 12, 0, 0))
        self.notebook.add(self.tab_usb, text="☰ Список устройств (USB)", state="hidden")
        self._create_usb_tab_widgets(self.tab_usb)

        self.tab_hub = ttk.Frame(self.notebook, padding=(0, 12, 0, 0))
        self.notebook.add(self.tab_hub, text="☁ Удалённый сервер", state="hidden")
        self._create_hub_tab_widgets(self.tab_hub)

        self._create_link_panel()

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

    def _set_nav_active(self, selected_tab: str) -> None:
        for page, button in self._navigation_buttons.items():
            active = page == selected_tab
            button.configure(style="Sidebar.Current.Nav.TButton" if active else "Sidebar.Nav.TButton")
            icons = getattr(button, "_nav_icons", None)
            if icons:
                button.configure(image=icons[1] if active else icons[0])
            badge = self._nav_badges.get(page)
            if badge is not None:
                badge.configure(bg=theme.SURFACE_HOVER if active else theme.SIDEBAR)

    def _update_sidebar_badges(self) -> None:
        """Обновляет компактные счётчики и точки-индикаторы в левом сайдбаре."""
        if not hasattr(self, "_nav_badges"):
            return
        # 1. Парк: число готовых USB-устройств
        park_badge = self._nav_badges.get(str(self.park_view))
        if park_badge is not None:
            try:
                ready_count = sum(
                    1 for d in self.preview_grid.all_devices()
                    if getattr(d, "ready", False) or getattr(d, "status", "") == "device"
                )
            except Exception:
                ready_count = 0
            if ready_count > 0:
                park_badge.configure(text=str(ready_count), fg=theme.MUTED)
                park_badge.place(relx=1.0, x=-10, rely=0.5, anchor="e")
            else:
                park_badge.place_forget()

        # 2. Экран телефона: число открытых слотов
        insp_badge = self._nav_badges.get(str(self.inspector_panel))
        if insp_badge is not None:
            try:
                slot_count = len(getattr(self.inspector_panel, "_slots", {}))
            except Exception:
                slot_count = 0
            if slot_count > 0:
                insp_badge.configure(text=str(slot_count), fg=theme.ACCENT)
                insp_badge.place(relx=1.0, x=-10, rely=0.5, anchor="e")
            else:
                insp_badge.place_forget()

    def _create_link_panel(self) -> None:
        self.link_panel = DeviceLinkPanel(
            self.notebook,
            on_back=self.show_park,
            on_links_changed=self._update_device_names,
        )
        self.notebook.add(self.link_panel, text="🔗 Привязки", state="hidden")
        self._update_link_panel()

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
        self._set_nav_active(selected_tab)
        self._update_sidebar_badges()
        if previous_tab == str(self.inspector_panel):
            self._inspector_handoff = frozenset()
        if previous_tab == str(self.tab_scripts):
            self._stop_activity_poll()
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
            if script_tab == str(self.active_scenarios_view):
                self._refresh_activity_now()
                self.active_scenarios_view.tree.focus_set()
            elif script_tab == str(self.history_view):
                self._refresh_run_history()
                self.history_view.focus_set()
            elif script_tab == str(self.script_catalog_view):
                self.script_catalog_view.show_catalog()
            elif script_tab:
                self.tab_scripts.nametowidget(script_tab).focus_set()
        elif selected_tab:
            self.notebook.nametowidget(selected_tab).focus_set()
        self._sync_preview_devices()

    def _set_feedback(self, message: str, style: str = "Status.TLabel", duration: float = 6.0) -> None:
        self._feedback_message = message
        self._feedback_style = style
        self._feedback_expires_at = time.time() + duration
        try:
            if hasattr(self, "status_msg_label") and hasattr(self.root, "winfo_exists") and self.root.winfo_exists():
                self.status_msg_label.config(text=message, style=style)
        except Exception:
            pass

    def _on_dialog_destroy(self, event: tk.Event, dialog: tk.Toplevel) -> None:
        if event.widget is dialog and dialog in self._open_dialogs:
            self._open_dialogs.remove(dialog)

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
        self._stop_activity_poll()
        self._activity_worker.shutdown(wait=False, cancel_futures=True)
        self._stop_warmup_auto_poll()
        self._warmup_auto_worker.shutdown(wait=False, cancel_futures=True)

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

    @staticmethod
    def _storage_dir() -> Path:
        return get_default_storage_dir()
