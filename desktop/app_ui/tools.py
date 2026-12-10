"""Диалоги настройки, диагностика USB и экспорт отчётов."""

from __future__ import annotations

import json
import re
import tkinter as tk
from functools import partial
from tkinter import filedialog, messagebox, ttk

from desktop import __version__, scrolling, theme
from desktop.adb_client import AdbClient, DeviceInfo
from desktop.android_network import inspect_android_network
from desktop.gateway_lab_dialog import GatewayLabDialog
from desktop.network_profiles import NetworkProfiles
from desktop.proxy_dialog import USBProxyDialog
from desktop.route_check import verify_android_route
from desktop.support_report import build_support_report, write_support_archive
from desktop.usb_setup_status import assess_usb_setup
from desktop.usb_setup_view import UsbSetupView


class ToolsSection:
    """Диалоги настройки, диагностика USB и экспорт отчётов."""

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
        profiles = NetworkProfiles(adb, self._storage_dir() / "network-profiles.sqlite3")
        run_action = partial(profiles.run, serials)
        window = USBProxyDialog(
            self.root, targets, run_action, excluded=excluded, profiles=profiles,
            read_network=partial(inspect_android_network, adb),
            verify_route=partial(verify_android_route, adb),
            get_saved_proxy=self._choose_saved_http_proxy,
        )
        self._open_dialogs.append(window)
        window.bind("<Destroy>", lambda event: self._on_dialog_destroy(event, window), add="+")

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
        dialog.minsize(500, 340)
        dialog.configure(background=theme.BACKGROUND)
        self._open_dialogs.append(dialog)
        dialog.bind("<Destroy>", lambda event: self._on_dialog_destroy(event, dialog))
        dialog.bind("<Escape>", lambda _event: dialog.destroy())
        content = ttk.Frame(dialog, padding=16)
        content.pack(fill=tk.BOTH, expand=True)
        buttons = ttk.Frame(content)
        buttons.pack(side=tk.BOTTOM, fill=tk.X, pady=(12, 0))
        text_panel = ttk.Frame(content, style="Panel.TFrame", padding=10)
        text_panel.pack(fill=tk.BOTH, expand=True)
        preview = tk.Text(
            text_panel, width=64, height=18, font=theme.MONO_FONT,
            background=theme.SURFACE, foreground=theme.TEXT, relief=tk.FLAT, highlightthickness=0,
        )
        preview.insert("1.0", json.dumps(report, ensure_ascii=False, indent=2))
        preview.configure(state=tk.DISABLED)
        preview.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrolling.attach_scrollbar(preview)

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
        ttk.Button(buttons, text="Закрыть", style="Quiet.TButton", command=dialog.destroy).pack(side=tk.RIGHT, padx=8)

    def show_settings_dialog(self) -> None:
        """Единое окно всех настроек DroidHub Desktop."""
        for dlg in self._open_dialogs:
            if getattr(dlg, "_droidhub_role", None) == "settings":
                dlg.lift()
                dlg.focus_set()
                return

        win = tk.Toplevel(self.root)
        win._droidhub_role = "settings"
        self._open_dialogs.append(win)
        win.bind("<Destroy>", lambda event: self._on_dialog_destroy(event, win), add="+")
        win.title("Настройки DroidHub")
        win.geometry("640x520")
        win.minsize(540, 420)
        win.transient(self.root)
        win.configure(background=theme.BACKGROUND)
        win.bind("<Escape>", lambda _event: win.destroy())

        outer = ttk.Frame(win, padding=(16, 16, 16, 12))
        outer.pack(fill=tk.BOTH, expand=True)

        ttk.Label(outer, text="Настройки", style="Title.TLabel").pack(anchor=tk.W, pady=(0, 12))

        canvas = tk.Canvas(outer, bg=theme.BACKGROUND, highlightthickness=0)
        scrolling.attach_scrollbar(canvas)
        scrolling.enable_canvas_scroll(canvas)
        body = ttk.Frame(canvas)
        win_id = canvas.create_window((0, 0), window=body, anchor=tk.NW)
        body.bind("<Configure>", lambda _e: canvas.configure(scrollregion=canvas.bbox("all")))
        canvas.bind("<Configure>", lambda e: canvas.itemconfig(win_id, width=e.width))
        canvas.pack(fill=tk.BOTH, expand=True)

        # 1. Пути к утилитам (ADB и scrcpy)
        paths_card = ttk.Frame(body, style="Panel.TFrame", padding=(16, 14))
        paths_card.pack(fill=tk.X, pady=(0, 12))
        paths_card.columnconfigure(0, weight=1)
        ttk.Label(paths_card, text="Пути к утилитам (ADB и scrcpy)", style="Header.Surface.TLabel").grid(
            row=0, column=0, sticky=tk.W, pady=(0, 10),
        )

        ttk.Label(paths_card, text="Исполняемый файл adb", style="Status.Surface.TLabel").grid(
            row=1, column=0, sticky=tk.W, pady=(0, 4),
        )
        adb_entry = ttk.Entry(paths_card, style="Surface.TEntry")
        adb_entry.insert(0, self.controller.adb_info.path or "")
        adb_entry.grid(row=2, column=0, sticky="ew", pady=(0, 10))

        ttk.Label(paths_card, text="Исполняемый файл scrcpy", style="Status.Surface.TLabel").grid(
            row=3, column=0, sticky=tk.W, pady=(0, 4),
        )
        scrcpy_entry = ttk.Entry(paths_card, style="Surface.TEntry")
        scrcpy_entry.insert(0, self.controller.scrcpy_info.path or "")
        scrcpy_entry.grid(row=4, column=0, sticky="ew", pady=(0, 12))

        paths_status = ttk.Label(paths_card, text="", style="Status.Surface.TLabel")
        paths_status.grid(row=5, column=0, sticky=tk.W)

        def save_paths() -> None:
            adb_val = adb_entry.get().strip() or None
            scrcpy_val = scrcpy_entry.get().strip() or None
            self.controller.refresh_binaries(custom_adb=adb_val, custom_scrcpy=scrcpy_val)
            self._update_binary_status_labels()
            self.trigger_refresh()
            adb_ok = "найден" if self.controller.adb_info.found else "не найден"
            scrcpy_ok = "найден" if self.controller.scrcpy_info.found else "не найден"
            paths_status.configure(text=f"Сохранено · ADB {adb_ok}, scrcpy {scrcpy_ok}")

        ttk.Button(
            paths_card, text="Сохранить и проверить", style="Surface.Primary.TButton", command=save_paths,
        ).grid(row=5, column=0, sticky=tk.E)

        # 2. USB и устройства
        usb_card = ttk.Frame(body, style="Panel.TFrame", padding=(16, 14))
        usb_card.pack(fill=tk.X, pady=(0, 12))
        ttk.Label(usb_card, text="USB и локальные устройства", style="Header.Surface.TLabel").pack(anchor=tk.W, pady=(0, 4))
        ttk.Label(
            usb_card,
            text="Пошаговая диагностика USB-подключения и расширенный список устройств ADB.",
            style="Status.Surface.TLabel",
            wraplength=540,
        ).pack(anchor=tk.W, pady=(0, 10))
        usb_btns = ttk.Frame(usb_card, style="Surface.TFrame")
        usb_btns.pack(fill=tk.X)
        ttk.Button(
            usb_btns, text="Мастер подключения USB…", style="Surface.TButton",
            command=lambda: (win.destroy(), self.show_usb_setup()),
        ).pack(side=tk.LEFT, padx=(0, 8))
        ttk.Button(
            usb_btns, text="Список устройств USB…", style="Surface.TButton",
            command=lambda: (win.destroy(), self.open_extra_screen(self.tab_usb)),
        ).pack(side=tk.LEFT)

        # 3. Удалённый сервер (Hub) и стенд
        hub_card = ttk.Frame(body, style="Panel.TFrame", padding=(16, 14))
        hub_card.pack(fill=tk.X, pady=(0, 8))
        ttk.Label(hub_card, text="Удалённый сервер (Hub) и стенд", style="Header.Surface.TLabel").pack(anchor=tk.W, pady=(0, 4))
        ttk.Label(
            hub_card,
            text="Настройка подключения к серверу DroidHub, привязка USB-серийников к устройствам Hub и симуляция шлюза.",
            style="Status.Surface.TLabel",
            wraplength=540,
        ).pack(anchor=tk.W, pady=(0, 10))
        hub_btns = ttk.Frame(hub_card, style="Surface.TFrame")
        hub_btns.pack(fill=tk.X)
        ttk.Button(
            hub_btns, text="Подключение Hub…", style="Surface.TButton",
            command=lambda: (win.destroy(), self.open_extra_screen(self.tab_hub)),
        ).pack(side=tk.LEFT, padx=(0, 8))
        ttk.Button(
            hub_btns, text="Привязки USB и Hub…", style="Surface.TButton",
            command=lambda: (win.destroy(), self.open_extra_screen(self.link_panel)),
        ).pack(side=tk.LEFT, padx=(0, 8))
        ttk.Button(
            hub_btns, text="Шлюз стенда…", style="Surface.TButton",
            command=lambda: (win.destroy(), self._open_gateway_lab()),
        ).pack(side=tk.LEFT)

        footer = ttk.Frame(outer)
        footer.pack(fill=tk.X, pady=(10, 0))
        ttk.Button(footer, text="Закрыть", style="Quiet.TButton", command=win.destroy).pack(side=tk.RIGHT)

    def show_help_dialog(self) -> None:
        """Единое окно справки со всеми объяснениями по работе DroidHub."""
        for dlg in self._open_dialogs:
            if getattr(dlg, "_droidhub_role", None) == "help":
                dlg.lift()
                dlg.focus_set()
                return

        help_win = tk.Toplevel(self.root)
        help_win._droidhub_role = "help"
        self._open_dialogs.append(help_win)
        try:
            help_win.bind("<Destroy>", lambda event: self._on_dialog_destroy(event, help_win), add="+")
        except Exception:
            pass
        help_win.title("Справка DroidHub")
        help_win.geometry("760x560")
        help_win.minsize(620, 440)
        help_win.transient(self.root)
        help_win.configure(background=theme.BACKGROUND)
        help_win.bind("<Escape>", lambda _event: help_win.destroy())

        frame = ttk.Frame(help_win, padding=16)
        frame.pack(fill=tk.BOTH, expand=True)

        header = ttk.Frame(frame)
        header.pack(fill=tk.X, pady=(0, 12))
        ttk.Label(header, text="Справка", style="Title.TLabel").pack(side=tk.LEFT)

        seg_holder = ttk.Frame(header, style="Panel.TFrame", padding=3)
        seg_holder.pack(side=tk.RIGHT)

        text_panel = ttk.Frame(frame, style="Panel.TFrame", padding=12)
        text_panel.pack(fill=tk.BOTH, expand=True)

        txt = tk.Text(
            text_panel, wrap=tk.WORD, font=theme.BODY_FONT, padx=8, pady=8,
            bg=theme.SURFACE, fg=theme.TEXT, relief=tk.FLAT, highlightthickness=0,
            spacing1=2, spacing3=4,
        )
        txt.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrolling.attach_scrollbar(txt)

        network_guide = (
            "Как устроена сеть и каскады (простыми словами)\n\n"
            "1. Зачем нужен каскад:\n"
            "   Телефон сначала подключается к российскому серверу (мосту), а мост уже\n"
            "   перенаправляет трафик на зарубежный сервер (например, DE, BG или US).\n"
            "   В итоге провайдер видит связь с мостом, а сайты видят зарубежный IP.\n\n"
            "2. Как дать каждому телефону свой IP:\n"
            "   Один зарубежный сервер по умолчанию имеет только 1 белый IP.\n"
            "   Чтобы несколько телефонов не сидели на одном адресе, к каждому телефону\n"
            "   привязывается свой личный выход (SOCKS5-прокси или доп. IP).\n\n"
            "3. Порядок настройки (3 шага):\n"
            "   • Шаг 1: Во вкладке «Сеть → Каскады и серверы» убедитесь, что выбран нужный\n"
            "     каскад и «Проверить доступность» показывает OK.\n"
            "   • Шаг 2: Во вкладке «Телефоны и трафик» выберите телефон → «Настроить привязку…»\n"
            "     → укажите страну и каскад → «Применить на телефон» (ссылка улетит в V2Box).\n"
            "   • Шаг 3: Нажмите «Проверить IP и страну» — статус должен стать «Готов».\n\n"
            "4. Защита сценариев:\n"
            "   Перед запуском прогрева программа сама проверяет IP и страну телефона\n"
            "   и не запустит сценарий, если страна не совпадает или VPN выключен."
        )

        workflow_guide = (
            "Работа с Парком, Сценариями и Хранилищем\n\n"
            "1. Парк устройств:\n"
            "   • Одиночный клик по карточке открывает детали телефона в правой панели.\n"
            "   • Чекбокс на карточке выбирает телефоны для массовых действий (экраны, сценарии, прокси).\n"
            "   • Двойной клик сразу открывает живой экран телефона (до 3 экранов рядом).\n\n"
            "2. Сценарии и многодневный прогрев:\n"
            "   • «Активные» — текущие запуски и планы отлеги по дням (пауза, запуск дня, завершение).\n"
            "   • «Каталог» — выбор сценария для запуска (диагностика, проверка приложений, прогрев).\n"
            "   • «История запусков» — сохранённые отчёты. Двойной клик открывает подробный отчёт.\n\n"
            "3. Хранилище:\n"
            "   • Локальное зашифрованное хранилище аккаунтов и прокси.\n"
            "   • При настройке прогрева или привязки сети используйте кнопку «Из Хранилища…»,\n"
            "     чтобы подставить запись без ручного копирования паролей и ключей."
        )

        sections = [
            ("usb", "USB и утилиты", self.controller.get_instructions(), theme.MONO_FONT),
            ("network", "Сеть и каскады", network_guide, theme.BODY_FONT),
            ("workflow", "Сценарии и Хранилище", workflow_guide, theme.BODY_FONT),
        ]
        seg_buttons: dict[str, ttk.Button] = {}

        def select_section(key: str) -> None:
            for s_key, _title, content, s_font in sections:
                seg_buttons[s_key].configure(
                    style="Current.Segmented.TButton" if s_key == key else "Segmented.TButton",
                )
                if s_key == key:
                    txt.configure(state=tk.NORMAL, font=s_font)
                    txt.delete("1.0", tk.END)
                    txt.insert("1.0", content)
                    txt.yview_moveto(0.0)
                    txt.configure(state=tk.DISABLED)

        for s_key, title, _content, _font in sections:
            btn = ttk.Button(
                seg_holder, text=title, style="Segmented.TButton",
                command=lambda k=s_key: select_section(k),
            )
            btn.pack(side=tk.LEFT, padx=1)
            seg_buttons[s_key] = btn

        select_section("usb")

        btn_row = ttk.Frame(frame)
        btn_row.pack(fill=tk.X, pady=(12, 0))
        ttk.Button(btn_row, text="Закрыть", style="Primary.TButton", command=help_win.destroy).pack(side=tk.RIGHT)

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
        paths_win.configure(background=theme.BACKGROUND)
        paths_win.bind("<Escape>", lambda _event: paths_win.destroy())

        frame = ttk.Frame(paths_win, padding=16)
        frame.pack(fill=tk.BOTH, expand=True)
        frame.columnconfigure(0, weight=1)

        ttk.Label(frame, text="Путь к исполняемому файлу adb:", style="Header.TLabel").grid(row=0, column=0, sticky=tk.W, pady=(0, 4))
        adb_entry = ttk.Entry(frame, width=54, style="Search.TEntry")
        adb_entry.insert(0, self.controller.adb_info.path or "")
        adb_entry.grid(row=1, column=0, columnspan=2, sticky="ew", pady=(0, 12))

        ttk.Label(frame, text="Путь к исполняемому файлу scrcpy:", style="Header.TLabel").grid(row=2, column=0, sticky=tk.W, pady=(0, 4))
        scrcpy_entry = ttk.Entry(frame, width=54, style="Search.TEntry")
        scrcpy_entry.insert(0, self.controller.scrcpy_info.path or "")
        scrcpy_entry.grid(row=3, column=0, columnspan=2, sticky="ew", pady=(0, 16))

        def save_paths() -> None:
            adb_val = adb_entry.get().strip() or None
            scrcpy_val = scrcpy_entry.get().strip() or None
            self.controller.refresh_binaries(custom_adb=adb_val, custom_scrcpy=scrcpy_val)
            self._update_binary_status_labels()
            self.trigger_refresh()
            paths_win.destroy()

        btn_box = ttk.Frame(frame)
        btn_box.grid(row=4, column=0, columnspan=2, sticky=tk.E)

        ttk.Button(btn_box, text="Отмена", style="Quiet.TButton", command=paths_win.destroy).pack(side=tk.RIGHT, padx=(8, 0))
        ttk.Button(btn_box, text="Сохранить и проверить", style="Primary.TButton", command=save_paths).pack(side=tk.RIGHT)
