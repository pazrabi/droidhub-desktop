"""Вкладка «Сеть» для управления каскадами, привязками прокси, выходными IP и диагностикой."""

from __future__ import annotations

import tkinter as tk
from collections.abc import Callable, Sequence
from concurrent.futures import ThreadPoolExecutor
from queue import Empty, SimpleQueue
from tkinter import messagebox, ttk
from typing import Any

from desktop import scrolling, theme
from desktop.adb_client import AdbClient, DeviceInfo
from desktop.edit_shortcuts import bind_edit_shortcuts
from desktop.network_service import (
    CascadeHealthReport,
    DiagnosticReport,
    NetworkService,
    check_cascade_health,
    country_matches,
    resolve_expected_country,
)
from desktop.network_store import (
    TRANSPORT_MODES,
    CascadeProfile,
    PhoneExitState,
    PhoneNetworkBinding,
)

MODE_LABELS = {
    "vless_cascade": "Каскад (V2Box)",
    "http_proxy": "HTTP-прокси",
    "socks5_proxy": "SOCKS5-прокси",
    "direct": "Без прокси (напрямую)",
}
LABELS_TO_MODE = {label: mode for mode, label in MODE_LABELS.items()}


def _show_network_help(parent: tk.Misc) -> None:
    """Открывает простую памятку о том, как устроена сеть и что нажимать."""
    win = tk.Toplevel(parent)
    win.title("Как работает сеть в DroidHub")
    win.minsize(600, 400)
    win.transient(parent.winfo_toplevel())
    win.configure(background=theme.BACKGROUND)
    win.bind("<Escape>", lambda _e: win.destroy())

    body = ttk.Frame(win, padding=18)
    body.pack(fill=tk.BOTH, expand=True)

    ttk.Label(
        body,
        text="Как устроена сеть и каскад (простыми словами)",
        style="Title.TLabel",
    ).pack(anchor="w", pady=(0, 10))

    guide = (
        "1. Зачем нужен каскад:\n"
        "   Телефон сначала подключается к российскому серверу (Москве), а Москва уже\n"
        "   перенаправляет трафик на зарубежный сервер (Болгария или США).\n"
        "   В итоге интернет-провайдер видит только связь с Москвой, а сайты видят\n"
        "   зарубежный IP.\n\n"
        "2. Как дать каждому телефону свой IP:\n"
        "   Один зарубежный сервер по умолчанию имеет только 1 белый IP.\n"
        "   Чтобы 5–20 телефонов не сидели на одном адресе, на зарубежном сервере\n"
        "   к каждому телефону привязывается свой личный выход (SOCKS5-прокси или доп. IP).\n\n"
        "3. Что делать в этом окне (3 шага):\n"
        "   • Шаг 1: Во вкладке «Каскады и серверы» убедитесь, что выбран нужный каскад\n"
        "     (например, RU → BG или RU → US) и кнопка «Проверить каскад» показывает OK.\n"
        "   • Шаг 2: Выберите телефон → «Настроить…» → укажите страну (BG / US)\n"
        "     и каскад → нажмите «Применить на телефон» (ссылка улетит в V2Box).\n"
        "   • Шаг 3: Нажмите «Проверить IP и страну» — статус должен стать «Готов».\n\n"
        "4. Защита сценариев:\n"
        "   В «Прогреве аккаунтов» можно указать нужную страну (например, BG или US).\n"
        "   Перед запуском программа сама проверит IP телефона и не запустит прогрев,\n"
        "   если страна не совпадает или VPN выключен."
    )
    ttk.Label(body, text=guide, justify="left", wraplength=560).pack(anchor="w", fill=tk.BOTH, expand=True)
    ttk.Button(body, text="Понятно", style="Primary.TButton", command=win.destroy).pack(anchor="e", pady=(12, 0))


class _CascadeDialog(tk.Toplevel):
    """Модальное окно создания/редактирования универсального профиля каскада."""

    def __init__(
        self,
        parent: tk.Misc,
        profile: CascadeProfile | None,
        on_save: Callable[[CascadeProfile], None],
    ) -> None:
        super().__init__(parent)
        self._profile = profile
        self._on_save = on_save
        self.title("Профиль каскада / сервера")
        self.minsize(560, 420)
        self.transient(parent.winfo_toplevel())
        self.grab_set()
        self.configure(background=theme.BACKGROUND)
        self.bind("<Escape>", lambda _e: self.destroy())

        body = ttk.Frame(self, padding=16)
        body.pack(fill=tk.BOTH, expand=True)
        body.columnconfigure(1, weight=1)

        p = profile or CascadeProfile(id="", name="", protocol="vless_cascade")

        self.name_var = tk.StringVar(value=p.name)
        self.proto_var = tk.StringVar(value=p.protocol)
        self.entry_host_var = tk.StringVar(value=p.entry_host)
        self.entry_port_var = tk.StringVar(value=str(p.entry_port))
        self.exit_host_var = tk.StringVar(value=p.exit_host)
        self.exit_port_var = tk.StringVar(value=str(p.exit_port))
        self.country_var = tk.StringVar(value=p.expected_country)
        self.active_var = tk.BooleanVar(value=p.is_active)

        rows = [
            ("Название", ttk.Entry(body, textvariable=self.name_var)),
            ("Протокол", ttk.Combobox(body, textvariable=self.proto_var, values=list(TRANSPORT_MODES), state="readonly")),
            ("Мост (Entry host)", ttk.Entry(body, textvariable=self.entry_host_var)),
            ("Порт моста", ttk.Entry(body, textvariable=self.entry_port_var)),
            ("Выход (Exit host)", ttk.Entry(body, textvariable=self.exit_host_var)),
            ("Порт выхода", ttk.Entry(body, textvariable=self.exit_port_var)),
            ("Страна выхода (ISO / ANY_FOREIGN)", ttk.Entry(body, textvariable=self.country_var)),
        ]
        for idx, (label, widget) in enumerate(rows):
            ttk.Label(body, text=label).grid(row=idx, column=0, sticky="w", pady=4, padx=(0, 12))
            widget.grid(row=idx, column=1, sticky="ew", pady=4)

        ttk.Label(body, text="Шаблон VLESS (опц.)").grid(row=len(rows), column=0, sticky="nw", pady=4, padx=(0, 12))
        self.vless_text = tk.Text(
            body, height=3, wrap="word",
            bg=theme.RECESS, fg=theme.TEXT, insertbackground=theme.TEXT,
            relief=tk.FLAT, highlightthickness=1, highlightbackground=theme.BORDER_SUBTLE,
        )
        self.vless_text.grid(row=len(rows), column=1, sticky="ew", pady=4)
        self.vless_text.insert("1.0", p.vless_template)

        ttk.Label(body, text="Заметки").grid(row=len(rows) + 1, column=0, sticky="w", pady=4, padx=(0, 12))
        self.notes_var = tk.StringVar(value=p.notes)
        ttk.Entry(body, textvariable=self.notes_var).grid(row=len(rows) + 1, column=1, sticky="ew", pady=4)

        ttk.Checkbutton(body, text="Сделать активным каскадом по умолчанию", variable=self.active_var).grid(
            row=len(rows) + 2, column=1, sticky="w", pady=(6, 12),
        )

        btns = ttk.Frame(body)
        btns.grid(row=len(rows) + 3, column=0, columnspan=2, sticky="e")
        ttk.Button(btns, text="Отмена", command=self.destroy).pack(side=tk.RIGHT, padx=(8, 0))
        ttk.Button(btns, text="Сохранить", style="Primary.TButton", command=self._save).pack(side=tk.RIGHT)

    def _save(self) -> None:
        try:
            entry_port = int(self.entry_port_var.get().strip() or "443")
            exit_port = int(self.exit_port_var.get().strip() or "8443")
        except ValueError:
            messagebox.showerror("Каскад", "Порты должны быть целыми числами.", parent=self)
            return
        try:
            saved = CascadeProfile(
                id=self._profile.id if self._profile else "",
                name=self.name_var.get(),
                protocol=self.proto_var.get(),
                entry_host=self.entry_host_var.get(),
                entry_port=entry_port,
                exit_host=self.exit_host_var.get(),
                exit_port=exit_port,
                expected_country=self.country_var.get(),
                vless_template=self.vless_text.get("1.0", "end").strip(),
                notes=self.notes_var.get(),
                is_active=self.active_var.get(),
            )
            self._on_save(saved)
            self.destroy()
        except ValueError as exc:
            messagebox.showerror("Каскад", str(exc), parent=self)


class _BindingDialog(tk.Toplevel):
    """Модальное окно настройки сетевой привязки телефона."""

    def __init__(
        self,
        parent: tk.Misc,
        serial: str,
        display_name: str,
        binding: PhoneNetworkBinding | None,
        cascades: Sequence[CascadeProfile],
        on_save: Callable[[PhoneNetworkBinding], None],
        get_saved_proxy: Callable[[tk.Misc], str | None] | None = None,
        get_saved_vless: Callable[[tk.Misc], str | None] | None = None,
    ) -> None:
        super().__init__(parent)
        self._serial = serial
        self._on_save = on_save
        self._cascades = list(cascades)
        self.title(f"Привязка сети — {display_name}")
        self.minsize(540, 390)
        self.transient(parent.winfo_toplevel())
        self.grab_set()
        self.configure(background=theme.BACKGROUND)
        self.bind("<Escape>", lambda _e: self.destroy())

        b = binding or PhoneNetworkBinding(serial=serial)
        body = ttk.Frame(self, padding=16)
        body.pack(fill=tk.BOTH, expand=True)
        body.columnconfigure(1, weight=1)

        self.slot_var = tk.StringVar(value=b.slot_name)
        self.mode_var = tk.StringVar(value=MODE_LABELS.get(b.mode, MODE_LABELS["vless_cascade"]))
        self._cascade_map = {"(По умолчанию — активный)": ""}
        selected_cascade_label = "(По умолчанию — активный)"
        for c in self._cascades:
            label = f"{c.name} [{c.expected_country or '—'}]"
            self._cascade_map[label] = c.id
            if c.id == b.cascade_id:
                selected_cascade_label = label
        self.cascade_var = tk.StringVar(value=selected_cascade_label)
        self.endpoint_var = tk.StringVar(value=b.endpoint)
        self.country_var = tk.StringVar(value=b.expected_country)
        self.rotation_var = tk.StringVar(value=b.rotation_url)
        self._get_saved_proxy = get_saved_proxy
        self._get_saved_vless = get_saved_vless

        rows = [
            ("Имя слота (напр. phone-01)", ttk.Entry(body, textvariable=self.slot_var)),
            ("Как подключается телефон", ttk.Combobox(body, textvariable=self.mode_var, values=list(MODE_LABELS.values()), state="readonly")),
            ("Через какой каскад", ttk.Combobox(body, textvariable=self.cascade_var, values=list(self._cascade_map.keys()), state="readonly")),
            ("Адрес прокси (если HTTP/SOCKS5)", ttk.Entry(body, textvariable=self.endpoint_var)),
            ("Нужная страна (BG, US или ANY_FOREIGN)", ttk.Entry(body, textvariable=self.country_var)),
            ("Ссылка смены IP (если есть)", ttk.Entry(body, textvariable=self.rotation_var)),
        ]
        self._endpoint_row_widgets: list[tk.Widget] = []
        self._vless_row_widgets: list[tk.Widget] = []
        for idx, (label, widget) in enumerate(rows):
            lbl = ttk.Label(body, text=label)
            lbl.grid(row=idx, column=0, sticky="w", pady=4, padx=(0, 12))
            widget.grid(row=idx, column=1, sticky="ew", pady=4)
            if isinstance(widget, ttk.Entry):
                bind_edit_shortcuts(widget)
            if idx == 3:
                self._endpoint_row_widgets.extend([lbl, widget])
        if get_saved_proxy is not None:
            btn_p = ttk.Button(body, text="Из Хранилища…", command=self._use_saved_proxy)
            btn_p.grid(row=3, column=2, sticky=tk.W, padx=(8, 0))
            self._endpoint_row_widgets.append(btn_p)

        vless_lbl = ttk.Label(body, text="Персональная vless:// ссылка")
        vless_lbl.grid(row=len(rows), column=0, sticky="nw", pady=4, padx=(0, 12))
        self.vless_text = tk.Text(
            body, height=3, wrap="word",
            bg=theme.RECESS, fg=theme.TEXT, insertbackground=theme.TEXT,
            relief=tk.FLAT, highlightthickness=1, highlightbackground=theme.BORDER_SUBTLE,
        )
        self.vless_text.grid(row=len(rows), column=1, sticky="ew", pady=4)
        self.vless_text.insert("1.0", b.vless_uri)
        bind_edit_shortcuts(self.vless_text)
        self._vless_row_widgets.extend([vless_lbl, self.vless_text])
        if get_saved_vless is not None:
            btn_v = ttk.Button(body, text="Из Хранилища…", command=self._use_saved_vless)
            btn_v.grid(row=len(rows), column=2, sticky=tk.NW, padx=(8, 0), pady=4)
            self._vless_row_widgets.append(btn_v)

        self.mode_var.trace_add("write", lambda *_: self._sync_mode_fields())
        self._sync_mode_fields()

        self.auto_apply_var = tk.BooleanVar(value=True)
        ttk.Checkbutton(
            body,
            text="Сразу применить и включить на телефоне",
            variable=self.auto_apply_var,
        ).grid(row=len(rows) + 1, column=1, sticky="w", pady=(6, 0))

        btns = ttk.Frame(body)
        btns.grid(row=len(rows) + 2, column=0, columnspan=3, sticky="e", pady=(12, 0))
        ttk.Button(btns, text="Отмена", style="Quiet.TButton", command=self.destroy).pack(side=tk.RIGHT, padx=(8, 0))
        ttk.Button(btns, text="Сохранить", style="Primary.TButton", command=self._save).pack(side=tk.RIGHT)

    def _sync_mode_fields(self) -> None:
        mode = LABELS_TO_MODE.get(self.mode_var.get(), "")
        show_endpoint = mode == "http_proxy"
        show_vless = mode == "vless_cascade"
        for w in self._endpoint_row_widgets:
            if show_endpoint:
                w.grid()
            else:
                w.grid_remove()
        for w in self._vless_row_widgets:
            if show_vless:
                w.grid()
            else:
                w.grid_remove()

    def _use_saved_proxy(self) -> None:
        if self._get_saved_proxy is not None and (endpoint := self._get_saved_proxy(self)) is not None:
            self.mode_var.set(MODE_LABELS["http_proxy"])
            self.endpoint_var.set(endpoint)

    def _use_saved_vless(self) -> None:
        if self._get_saved_vless is not None and (uri := self._get_saved_vless(self)) is not None:
            self.mode_var.set(MODE_LABELS["vless_cascade"])
            self.vless_text.delete("1.0", "end")
            self.vless_text.insert("1.0", uri)

    def _save(self) -> None:
        cascade_id = self._cascade_map.get(self.cascade_var.get(), "")
        mode = LABELS_TO_MODE.get(self.mode_var.get(), self.mode_var.get())
        binding = PhoneNetworkBinding(
            serial=self._serial,
            slot_name=self.slot_var.get(),
            mode=mode,
            cascade_id=cascade_id,
            endpoint=self.endpoint_var.get(),
            vless_uri=self.vless_text.get("1.0", "end").strip(),
            expected_country=self.country_var.get(),
            rotation_url=self.rotation_var.get(),
        )
        auto_apply = bool(self.auto_apply_var.get())
        self.destroy()
        self._on_save(binding, auto_apply)


class _DiagnosticsDialog(tk.Toplevel):
    """Окно пошаговой диагностики сети телефона с кнопками починки."""

    def __init__(
        self,
        parent: tk.Misc,
        display_name: str,
        report: DiagnosticReport,
        on_fix: Callable[[str], tuple[bool, str]],
        on_rerun: Callable[[], DiagnosticReport],
    ) -> None:
        super().__init__(parent)
        self._on_fix = on_fix
        self._on_rerun = on_rerun
        self.title(f"Диагностика сети — {display_name}")
        self.minsize(640, 380)
        self.transient(parent.winfo_toplevel())
        self.configure(background=theme.BACKGROUND)
        self.bind("<Escape>", lambda _e: self.destroy())

        self._container = ttk.Frame(self, padding=16)
        self._container.pack(fill=tk.BOTH, expand=True)
        self._render(report)

    def _render(self, report: DiagnosticReport) -> None:
        for child in self._container.winfo_children():
            child.destroy()

        header_text = "Сеть телефона готова к работе" if report.ok else "Обнаружены проблемы с сетью"
        ttk.Label(self._container, text=header_text, style="Title.TLabel").pack(anchor="w", pady=(0, 10))

        canvas = tk.Canvas(self._container, bg=theme.BACKGROUND, highlightthickness=0)
        canvas.pack(fill=tk.BOTH, expand=True)
        scrolling.attach_scrollbar(canvas)
        scrolling.enable_canvas_scroll(canvas)

        steps_frame = ttk.Frame(canvas)
        win_id = canvas.create_window((0, 0), window=steps_frame, anchor="nw")
        steps_frame.bind("<Configure>", lambda _e: canvas.configure(scrollregion=canvas.bbox("all")))
        canvas.bind("<Configure>", lambda e: canvas.itemconfig(win_id, width=e.width))

        for step in report.steps:
            row = ttk.Frame(steps_frame, style="Panel.TFrame", padding=(12, 10))
            row.pack(fill=tk.X, pady=4)
            badge = {"ok": "✓", "warn": "!", "error": "✕"}.get(step.status, "•")
            ttk.Label(row, text=f"{badge} {step.title}", style="Header.Surface.TLabel").pack(anchor="w")
            ttk.Label(row, text=step.detail, style="Status.Surface.TLabel", wraplength=540, justify="left").pack(anchor="w", pady=(2, 0))
            if step.fix_id:
                ttk.Button(
                    row,
                    text=step.fix_label or "Исправить",
                    style="Surface.TButton",
                    command=lambda fid=step.fix_id: self._run_fix(fid),
                ).pack(anchor="e", pady=(4, 0))

        footer = ttk.Frame(self._container)
        footer.pack(fill=tk.X, pady=(12, 0))
        ttk.Button(footer, text="Закрыть", style="Quiet.TButton", command=self.destroy).pack(side=tk.RIGHT)
        ttk.Button(footer, text="Повторить диагностику", style="Primary.TButton", command=self._rerun).pack(side=tk.RIGHT, padx=(0, 8))

    def _run_fix(self, fix_id: str) -> None:
        ok, msg = self._on_fix(fix_id)
        if not ok:
            messagebox.showwarning("Починка сети", msg, parent=self)
        self._rerun()

    def _rerun(self) -> None:
        self._render(self._on_rerun())


class NetworkView(ttk.Frame):
    """Полноценный модуль «Сеть» для управления каскадами, прокси и проверки IP/страны."""

    def __init__(
        self,
        parent: tk.Misc,
        *,
        service: NetworkService | None = None,
        get_adb: Callable[[], AdbClient | None],
        get_devices: Callable[[], Sequence[DeviceInfo]],
        get_device_label: Callable[[str], str] | None = None,
        get_saved_proxy: Callable[[tk.Misc], str | None] | None = None,
        get_saved_vless: Callable[[tk.Misc], str | None] | None = None,
    ) -> None:
        super().__init__(parent, padding=(18, 12, 18, 12))
        self.service = service or NetworkService()
        self._get_adb = get_adb
        self._get_devices = get_devices
        self._get_device_label = get_device_label or (lambda s: s)
        self._get_saved_proxy = get_saved_proxy
        self._get_saved_vless = get_saved_vless
        self._executor = ThreadPoolExecutor(max_workers=4, thread_name_prefix="DroidHubNet")
        self._events: SimpleQueue[tuple[str, Any]] = SimpleQueue()
        self._poll_id: str | None = None
        self._devices_by_serial: dict[str, DeviceInfo] = {}

        self._build_ui()
        self.refresh()
        self._poll_events()
        self.bind("<Destroy>", self._on_destroy, add="+")

    def _build_ui(self) -> None:
        top = ttk.Frame(self, style="Panel.TFrame", padding=(16, 12))
        top.pack(fill=tk.X, pady=(0, 10))
        top.columnconfigure(1, weight=1)

        ttk.Label(top, text="Модуль сети и каскадов", style="Title.Surface.TLabel").grid(row=0, column=0, sticky="w")
        self.active_cascade_label = ttk.Label(top, text="Активный каскад: не выбран", style="Status.Surface.TLabel")
        self.active_cascade_label.grid(row=0, column=1, sticky="w", padx=(16, 0))

        top_btns = ttk.Frame(top, style="Surface.TFrame")
        top_btns.grid(row=1, column=0, columnspan=3, sticky="w", pady=(8, 0))
        ttk.Button(top_btns, text="Проверить все IP", style="Surface.Primary.TButton", command=self._probe_all_phones).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(top_btns, text="Проверить каскад", style="Surface.TButton", command=self._check_active_cascade).pack(side=tk.LEFT)

        ttk.Label(
            top,
            text="Схема: Телефон (V2Box) → РФ-мост → Зарубежный сервер / Прокси → Интернет (проверяется перед сценариями)",
            style="Status.Surface.TLabel",
            wraplength=650,
            justify=tk.LEFT,
        ).grid(row=2, column=0, columnspan=3, sticky="w", pady=(8, 0))

        self.status_label = ttk.Label(self, text="Готово к проверке сети.", style="Status.TLabel")
        self.status_label.pack(anchor="w", pady=(0, 8))

        self.inner_tabs = ttk.Notebook(self)
        self.inner_tabs.pack(fill=tk.BOTH, expand=True)

        # --- Вкладка 1: Телефоны и трафик ---
        phones_tab = ttk.Frame(self.inner_tabs, padding=(0, 10, 0, 0))
        self.inner_tabs.add(phones_tab, text="Телефоны и трафик")

        phones_panel = ttk.Frame(phones_tab, style="Panel.TFrame", padding=10)
        phones_panel.pack(fill=tk.BOTH, expand=True)

        phone_cols = ("phone", "slot", "mode", "target", "expected", "exit_ip", "country", "status", "checked")
        self.phones_tree = ttk.Treeview(phones_panel, columns=phone_cols, show="headings", selectmode="extended")
        headings = {
            "phone": ("Телефон", 160, 120, True, tk.W),
            "slot": ("Слот", 86, 72, False, tk.W),
            "mode": ("Режим", 122, 100, True, tk.W),
            "target": ("Каскад / Прокси", 155, 115, True, tk.W),
            "expected": ("Ожид.", 56, 52, False, tk.CENTER),
            "exit_ip": ("Выходной IP", 118, 108, False, tk.W),
            "country": ("Страна", 64, 58, False, tk.CENTER),
            "status": ("Статус", 120, 96, True, tk.W),
            "checked": ("Проверено", 104, 92, False, tk.W),
        }
        for col, (title, width, minw, stretch, anchor) in headings.items():
            self.phones_tree.heading(col, text=title, anchor=anchor)
            self.phones_tree.column(col, width=width, minwidth=minw, stretch=stretch, anchor=anchor)
        xscroll = ttk.Scrollbar(phones_panel, orient=tk.HORIZONTAL, command=self.phones_tree.xview)
        self.phones_tree.configure(xscrollcommand=lambda first, last: (
            xscroll.set(first, last),
            xscroll.pack(side=tk.BOTTOM, fill=tk.X, pady=(4, 0)) if (float(first) > 0.0 or float(last) < 1.0) else xscroll.pack_forget(),
        ))
        self.phones_tree.pack(side=tk.TOP, fill=tk.BOTH, expand=True)
        scrolling.attach_scrollbar(self.phones_tree)
        self.phones_tree.bind("<Double-1>", lambda _e: self._edit_selected_binding())

        phone_menu = tk.Menu(self.phones_tree, tearoff=0)
        phone_menu.add_command(label="Проверить IP и страну", command=self._probe_selected)
        phone_menu.add_command(label="Настроить привязку…", command=self._edit_selected_binding)
        phone_menu.add_command(label="Применить на телефон", command=self._apply_selected)
        phone_menu.add_command(label="Сменить IP (Ротация)", command=self._rotate_selected)
        phone_menu.add_command(label="Диагностика и починка…", command=self._diagnose_selected)
        self.phones_tree.bind(
            "<Button-2>" if self.tk.call("tk", "windowingsystem") == "aqua" else "<Button-3>",
            lambda e: (
                row := self.phones_tree.identify_row(e.y),
                row and self.phones_tree.selection_set(row),
                phone_menu.tk_popup(e.x_root, e.y_root),
            ),
        )

        phone_actions = ttk.Frame(phones_tab, padding=(0, 10, 0, 0))
        phone_actions.pack(fill=tk.X)
        ttk.Button(phone_actions, text="Проверить IP и страну", style="Primary.TButton", command=self._probe_selected).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(phone_actions, text="Настроить привязку…", command=self._edit_selected_binding).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(phone_actions, text="Применить на телефон", command=self._apply_selected).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(phone_actions, text="Сменить IP (Ротация)", command=self._rotate_selected).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(phone_actions, text="Диагностика и починка…", command=self._diagnose_selected).pack(side=tk.LEFT)

        # --- Вкладка 2: Каскады и серверы ---
        cascades_tab = ttk.Frame(self.inner_tabs, padding=(0, 10, 0, 0))
        self.inner_tabs.add(cascades_tab, text="Каскады и серверы")

        cascades_panel = ttk.Frame(cascades_tab, style="Panel.TFrame", padding=10)
        cascades_panel.pack(fill=tk.BOTH, expand=True)

        c_cols = ("name", "protocol", "entry", "exit", "country", "active", "notes")
        self.cascades_tree = ttk.Treeview(cascades_panel, columns=c_cols, show="headings", selectmode="browse")
        c_headings = {
            "name": ("Название", 150),
            "protocol": ("Протокол", 100),
            "entry": ("Мост (Entry)", 140),
            "exit": ("Выход (Exit)", 140),
            "country": ("Страна", 65),
            "active": ("Активен", 65),
            "notes": ("Заметки", 160),
        }
        for col, (title, width) in c_headings.items():
            self.cascades_tree.heading(col, text=title)
            self.cascades_tree.column(col, width=width, minwidth=50, stretch=(col in {"name", "notes"}))
        self.cascades_tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrolling.attach_scrollbar(self.cascades_tree)
        self.cascades_tree.bind("<Double-1>", lambda _e: self._edit_cascade())

        c_actions = ttk.Frame(cascades_tab, padding=(0, 10, 0, 0))
        c_actions.pack(fill=tk.X)
        ttk.Button(c_actions, text="Добавить каскад…", style="Primary.TButton", command=self._add_cascade).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(c_actions, text="Редактировать…", command=self._edit_cascade).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(c_actions, text="Сделать активным", command=self._activate_cascade).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(c_actions, text="Проверить доступность", command=self._test_selected_cascade).pack(side=tk.LEFT, padx=(0, 6))
        ttk.Button(c_actions, text="Удалить", style="Danger.TButton", command=self._delete_cascade).pack(side=tk.RIGHT)

    def refresh(self) -> None:
        """Перечитывает устройства, каскады, привязки и состояния выхода."""
        devices = [d for d in self._get_devices() if d.serial and not d.is_network]
        self._devices_by_serial = {d.serial: d for d in devices}

        cascades = self.service.store.list_cascades()
        cascades_by_id = {c.id: c for c in cascades}
        active = self.service.store.get_active_cascade()
        if active is not None:
            self.active_cascade_label.configure(
                text=f"Активный каскад: {active.name} ({active.expected_country or '—'})"
            )
        else:
            self.active_cascade_label.configure(text="Активный каскад: не задан")

        # Обновление таблицы каскадов
        selected_cascade = self.cascades_tree.selection()
        self.cascades_tree.delete(*self.cascades_tree.get_children())
        for c in cascades:
            entry_str = f"{c.entry_host}:{c.entry_port}" if c.entry_host else "—"
            exit_str = f"{c.exit_host}:{c.exit_port}" if c.exit_host else "—"
            self.cascades_tree.insert(
                "",
                "end",
                iid=c.id,
                values=(
                    c.name,
                    c.protocol,
                    entry_str,
                    exit_str,
                    c.expected_country or "—",
                    "Да" if c.is_active else "",
                    c.notes,
                ),
            )
        if selected_cascade and self.cascades_tree.exists(selected_cascade[0]):
            self.cascades_tree.selection_set(selected_cascade[0])

        # Обновление таблицы телефонов
        bindings = self.service.store.list_bindings()
        states = self.service.store.list_exit_states()
        all_serials = list(dict.fromkeys([*self._devices_by_serial.keys(), *bindings.keys()]))

        selected_phones = self.phones_tree.selection()
        self.phones_tree.delete(*self.phones_tree.get_children())
        for serial in all_serials:
            binding = bindings.get(serial)
            state = states.get(serial)
            cascade = (
                cascades_by_id.get(binding.cascade_id)
                if binding and binding.cascade_id
                else active
            )
            label = self._get_device_label(serial)
            online = serial in self._devices_by_serial
            phone_col = label if online else f"{label} (офлайн)"
            slot = binding.slot_name if binding and binding.slot_name else "—"
            mode = MODE_LABELS.get(binding.mode, binding.mode) if binding else "Не задан"
            if binding and binding.mode == "http_proxy" and binding.endpoint:
                target = binding.endpoint
            elif cascade:
                target = cascade.name
            else:
                target = "—"
            expected_cc = resolve_expected_country(binding, cascade)
            exit_ip = state.exit_ip if state and state.exit_ip else "—"
            actual_cc = state.country_code if state and state.country_code else "—"
            status_text = self._format_phone_status(state, expected_cc)
            checked = self._format_checked_time(state.checked_at) if state and state.checked_at else "—"
            self.phones_tree.insert(
                "",
                "end",
                iid=serial,
                values=(phone_col, slot, mode, target, expected_cc or "—", exit_ip, actual_cc, status_text, checked),
            )
        for sid in selected_phones:
            if self.phones_tree.exists(sid):
                self.phones_tree.selection_add(sid)

    def select_phone(self, serial: str) -> None:
        self.inner_tabs.select(0)
        if self.phones_tree.exists(serial):
            self.phones_tree.selection_set(serial)
            self.phones_tree.see(serial)

    @staticmethod
    def _format_checked_time(raw: str) -> str:
        text = raw.strip()
        if len(text) >= 16 and text[4:5] == "-" and text[7:8] == "-":
            return f"{text[8:10]}.{text[5:7]} {text[11:16]}"
        return text.replace("T", " ").replace("+00:00", "")

    @staticmethod
    def _format_phone_status(state: PhoneExitState | None, expected_cc: str) -> str:
        if state is None:
            return "Нажмите «Проверить IP»"
        if state.last_error and not state.exit_ip:
            return f"Ошибка: {state.last_error[:45]}"
        if state.exit_ip:
            if expected_cc and not country_matches(state.country_code, expected_cc):
                return f"Не та страна ({state.country_code or '?'} вместо {expected_cc})"
            return f"Готов ({state.country_code or '?'})"
        return "Нет данных"

    def _selected_serials(self) -> list[str]:
        return list(self.phones_tree.selection())

    def _require_adb(self) -> AdbClient | None:
        adb = self._get_adb()
        if adb is None:
            messagebox.showwarning("Сеть", "ADB не найден или не инициализирован.", parent=self)
        return adb

    def _probe_all_phones(self) -> None:
        serials = [s for s in self._devices_by_serial.keys()]
        if not serials:
            self.status_label.configure(text="Нет подключённых USB-телефонов для проверки.")
            return
        self._run_probe(serials)

    def _probe_selected(self) -> None:
        serials = self._selected_serials()
        if not serials:
            messagebox.showinfo("Сеть", "Выберите телефон в таблице.", parent=self)
            return
        self._run_probe(serials)

    def _run_probe(self, serials: list[str]) -> None:
        adb = self._require_adb()
        if adb is None:
            return
        self.status_label.configure(text=f"Проверка IP и страны ({len(serials)} шт.)…")

        def task() -> None:
            for serial in serials:
                self.service.probe_phone(adb, serial)
            self._events.put(("probe_done", len(serials)))

        self._executor.submit(task)

    def _edit_selected_binding(self) -> None:
        serials = self._selected_serials()
        if not serials:
            messagebox.showinfo("Сеть", "Выберите телефон для настройки.", parent=self)
            return
        serial = serials[0]
        binding = self.service.store.get_binding(serial)
        cascades = self.service.store.list_cascades()
        _BindingDialog(
            self,
            serial,
            self._get_device_label(serial),
            binding,
            cascades,
            on_save=self._save_binding,
            get_saved_proxy=self._get_saved_proxy,
            get_saved_vless=self._get_saved_vless,
        )

    def _save_binding(self, binding: PhoneNetworkBinding, auto_apply: bool = False) -> None:
        self.service.store.save_binding(binding)
        self.status_label.configure(text=f"Привязка сохранена для {self._get_device_label(binding.serial)}.")
        self.refresh()
        if auto_apply and binding.serial in self._devices_by_serial:
            self._apply_serials([binding.serial])

    def _apply_selected(self) -> None:
        serials = self._selected_serials()
        if not serials:
            messagebox.showinfo("Сеть", "Выберите телефон.", parent=self)
            return
        self._apply_serials(serials)

    def _apply_serials(self, serials: list[str]) -> None:
        adb = self._require_adb()
        if adb is None:
            return
        self.status_label.configure(text="Применение сетевой конфигурации и запуск VPN…")

        def task() -> None:
            ok_count = 0
            last_msg = ""
            for serial in serials:
                ok, msg = self.service.apply_binding(adb, serial)
                if ok:
                    ok_count += 1
                    self.service.probe_phone(adb, serial)
                last_msg = msg
            self._events.put(("action_done", f"Применено: {ok_count}/{len(serials)}. {last_msg}"))

        self._executor.submit(task)

    def _rotate_selected(self) -> None:
        serials = self._selected_serials()
        if not serials:
            messagebox.showinfo("Сеть", "Выберите телефон.", parent=self)
            return
        adb = self._get_adb()
        self.status_label.configure(text="Запрос ротации IP…")

        def task() -> None:
            messages = []
            for serial in serials:
                _, msg = self.service.rotate_ip(adb, serial)
                messages.append(msg)
            self._events.put(("action_done", messages[0] if messages else "Готово"))

        self._executor.submit(task)

    def _diagnose_selected(self) -> None:
        serials = self._selected_serials()
        if not serials:
            messagebox.showinfo("Сеть", "Выберите телефон для диагностики.", parent=self)
            return
        adb = self._require_adb()
        if adb is None:
            return
        serial = serials[0]
        self.status_label.configure(text="Выполняется диагностика сети…")

        def task() -> None:
            report = self.service.diagnose_phone(adb, serial)

            def show() -> None:
                if not self.winfo_exists():
                    return
                self.refresh()
                _DiagnosticsDialog(
                    self,
                    self._get_device_label(serial),
                    report,
                    on_fix=lambda fid: self.service.apply_fix(adb, serial, fid),
                    on_rerun=lambda: self._rerun_diag(adb, serial),
                )

            self.after(0, show)

        self._executor.submit(task)

    def _rerun_diag(self, adb: AdbClient, serial: str) -> DiagnosticReport:
        report = self.service.diagnose_phone(adb, serial)
        self.refresh()
        return report

    def _add_cascade(self) -> None:
        _CascadeDialog(self, None, on_save=self._save_cascade)

    def _edit_cascade(self) -> None:
        sel = self.cascades_tree.selection()
        if not sel:
            messagebox.showinfo("Каскады", "Выберите каскад в списке.", parent=self)
            return
        profile = self.service.store.get_cascade(sel[0])
        if profile is not None:
            _CascadeDialog(self, profile, on_save=self._save_cascade)

    def _save_cascade(self, profile: CascadeProfile) -> None:
        self.service.store.save_cascade(profile)
        self.status_label.configure(text=f"Каскад «{profile.name}» сохранён.")
        self.refresh()

    def _activate_cascade(self) -> None:
        sel = self.cascades_tree.selection()
        if not sel:
            return
        updated = self.service.store.set_active_cascade(sel[0])
        if updated:
            self.status_label.configure(text=f"Активный каскад: {updated.name}.")
        self.refresh()

    def _delete_cascade(self) -> None:
        sel = self.cascades_tree.selection()
        if not sel:
            return
        if messagebox.askyesno("Удалить каскад", "Удалить выбранный профиль каскада?", parent=self):
            self.service.store.delete_cascade(sel[0])
            self.refresh()

    def _check_active_cascade(self) -> None:
        active = self.service.store.get_active_cascade()
        if active is None:
            self.status_label.configure(text="Нет активного каскада. Добавьте профиль во вкладке «Каскады и серверы».")
            return
        self._run_cascade_health(active)

    def _test_selected_cascade(self) -> None:
        sel = self.cascades_tree.selection()
        if not sel:
            return
        cascade = self.service.store.get_cascade(sel[0])
        if cascade is not None:
            self._run_cascade_health(cascade)

    def _run_cascade_health(self, cascade: CascadeProfile) -> None:
        self.status_label.configure(text=f"Проверка доступности «{cascade.name}»…")

        def task() -> None:
            report = check_cascade_health(cascade, timeout=3.0)
            self._events.put(("cascade_health", (cascade.name, report)))

        self._executor.submit(task)

    def _poll_events(self) -> None:
        self._poll_id = None
        try:
            while True:
                kind, payload = self._events.get_nowait()
                if kind == "probe_done":
                    self.status_label.configure(text=f"Проверка IP завершена ({payload} шт.).")
                    self.refresh()
                elif kind == "action_done":
                    self.status_label.configure(text=str(payload))
                    self.refresh()
                elif kind == "cascade_health":
                    name, report = payload
                    assert isinstance(report, CascadeHealthReport)
                    parts = []
                    for node in (report.entry, report.exit_node):
                        if node is not None:
                            parts.append(
                                f"{node.label}: {'OK ' + str(node.latency_ms) + ' мс' if node.ok else 'ОШИБКА (' + node.error + ')'}"
                            )
                    self.status_label.configure(text=f"Каскад «{name}»: " + (" | ".join(parts) if parts else "узлы не заданы"))
        except Empty:
            pass
        if self.winfo_exists():
            self._poll_id = self.after(150, self._poll_events)

    def _on_destroy(self, event: tk.Event) -> None:
        if event.widget is self:
            if self._poll_id is not None:
                try:
                    self.after_cancel(self._poll_id)
                except Exception:
                    pass
                self._poll_id = None
            self._executor.shutdown(wait=False, cancel_futures=True)
