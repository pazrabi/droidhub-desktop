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
        help_win.configure(background=theme.BACKGROUND)
        help_win.bind("<Escape>", lambda _event: help_win.destroy())

        frame = ttk.Frame(help_win, padding=16)
        frame.pack(fill=tk.BOTH, expand=True)

        text_panel = ttk.Frame(frame, style="Panel.TFrame", padding=10)
        text_panel.pack(fill=tk.BOTH, expand=True)

        txt = tk.Text(
            text_panel, wrap=tk.WORD, font=theme.MONO_FONT, padx=8, pady=8,
            bg=theme.SURFACE, fg=theme.TEXT, relief=tk.FLAT, highlightthickness=0,
        )
        txt.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrolling.attach_scrollbar(txt)

        txt.insert("1.0", self.controller.get_instructions())
        txt.configure(state=tk.DISABLED)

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
