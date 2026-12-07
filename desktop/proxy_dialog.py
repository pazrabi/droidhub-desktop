"""Диалог настройки системного HTTP-прокси Android."""

from __future__ import annotations

from collections.abc import Callable, Sequence
from datetime import datetime
from functools import partial
from queue import Empty, SimpleQueue
import sqlite3
from threading import Event, Thread
import tkinter as tk
from tkinter import messagebox, simpledialog, ttk
from typing import Protocol


from desktop import scrolling, theme
from desktop.android_network import NetworkInspectionResult
from desktop.network_profiles import NetworkProfiles, NetworkResult
from desktop.route_check import RouteCheckResult
from desktop.edit_shortcuts import bind_edit_shortcuts
from desktop.usb_proxy import validate_proxy_endpoint


class RunAction(Protocol):
    def __call__(
        self, action: str, endpoint: str | None, *, cancelled: Callable[[], bool],
    ) -> Sequence[NetworkResult]: ...


class RunRouteCheck(Protocol):
    def __call__(self, serial: str, ticket: str, *, cancelled: Event) -> RouteCheckResult: ...


ACTION_STATUS = {
    "read": "Чтение настроек…",
    "inspect": "Чтение сетевого состояния Android…",
    "route": "Ожидаем HTTPS-запрос из браузера Android…",
    "apply": "Применение прокси…",
    "clear": "Сброс прокси…",
    "restore": "Восстановление прежнего прокси…",
}


DialogResult = Sequence[NetworkResult] | NetworkInspectionResult | RouteCheckResult | None


def _run_action(
    run: RunAction, action: str, endpoint: str | None,
    results: SimpleQueue[DialogResult], cancelled: Event,
) -> None:
    try:
        results.put(run(action, endpoint, cancelled=cancelled.is_set))
    except Exception:
        results.put(None)


def _inspect_network(
    reader: Callable[[str], NetworkInspectionResult], serial: str, results: SimpleQueue[DialogResult],
) -> None:
    try:
        results.put(reader(serial))
    except Exception:
        results.put(NetworkInspectionResult(serial, message="Не удалось прочитать сетевое состояние."))


def _check_route(
    verify: RunRouteCheck, serial: str, ticket: str, results: SimpleQueue[DialogResult], cancelled: Event,
) -> None:
    try:
        results.put(verify(serial, ticket, cancelled=cancelled))
    except Exception:
        results.put(RouteCheckResult(serial, "Не удалось проверить исходящий маршрут."))


class USBProxyDialog(tk.Toplevel):
    def __init__(
        self, parent: tk.Misc, targets: Sequence[tuple[str, str]], run_action: RunAction,
        *, excluded: Sequence[str] = (), profiles: NetworkProfiles,
        read_network: Callable[[str], NetworkInspectionResult] | None = None,
        verify_route: RunRouteCheck | None = None,
        get_saved_proxy: Callable[[tk.Misc], str | None] | None = None,
    ) -> None:
        super().__init__(parent)
        self._run_action = run_action
        self._read_network = read_network
        self._verify_route = verify_route
        self._get_saved_proxy = get_saved_proxy
        self._route_results: dict[str, RouteCheckResult] = {}
        self._network_results: dict[str, NetworkInspectionResult] = {}
        self._profiles = profiles
        self._targets = dict(targets)
        self._excluded = tuple(excluded)
        self._results: SimpleQueue[DialogResult] = SimpleQueue()
        self._cancelled = Event()
        self._action: str | None = None
        self._poll_timer: str | None = None

        self.title("Сеть Android")
        self.minsize(880, 460)
        self.transient(parent.winfo_toplevel())
        self.configure(background=theme.BACKGROUND)
        self.protocol("WM_DELETE_WINDOW", self._request_close)
        self.bind("<Escape>", lambda _e: self._request_close())
        self.bind("<Destroy>", self._on_destroy, add="+")

        body = ttk.Frame(self, padding=16)
        body.pack(fill=tk.BOTH, expand=True)
        address = ttk.Frame(body)
        address.pack(fill=tk.X, pady=(0, 8))
        ttk.Label(address, text="Адрес и порт (host:port)").pack(side=tk.LEFT, padx=(0, 8))
        self.entry = ttk.Entry(address, style="Search.TEntry")
        self.entry.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=(0, 8))
        paste = ttk.Button(address, text="Вставить", style="Quiet.TButton", command=self._paste)
        paste.pack(side=tk.LEFT)
        bind_edit_shortcuts(self.entry)
        pick = None
        if get_saved_proxy is not None:
            pick = ttk.Button(address, text="Из Хранилища…", command=self._use_saved_proxy)
            pick.pack(side=tk.LEFT, padx=(8, 0))

        saved = ttk.Frame(body)
        saved.pack(fill=tk.X, pady=(0, 10))
        ttk.Label(saved, text="Профиль").pack(side=tk.LEFT, padx=(0, 8))
        self._saved_profile = ttk.Combobox(saved, state="readonly")
        self._saved_profile.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=(0, 8))
        self._saved_profile.bind("<<ComboboxSelected>>", self._use_profile)
        save = ttk.Button(saved, text="Сохранить профиль…", command=self._save_profile)
        save.pack(side=tk.LEFT)
        self._saved_endpoints: dict[str, str] = {}
        try:
            self._load_profiles()
        except (OSError, sqlite3.Error):
            self._saved_profile.state(["disabled"])

        table = ttk.Frame(body, style="Panel.TFrame", padding=10)
        table.pack(fill=tk.BOTH, expand=True)
        self.tree = ttk.Treeview(
            table, columns=("model", "serial", "assigned", "observed", "checked", "result"), show="headings", selectmode="browse",
            height=min(8, max(2, len(self._targets))),
        )
        for column, title, width in (
            ("model", "Модель", 105), ("serial", "Серийный номер", 125),
            ("assigned", "Назначено", 125), ("observed", "Прочитано", 125),
            ("checked", "Время", 70), ("result", "Результат", 300),
        ):
            self.tree.heading(column, text=title)
            self.tree.column(column, width=width, stretch=column == "result")
        self.tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrolling.attach_scrollbar(self.tree)

        for serial, model in self._targets.items():
            self.tree.insert("", tk.END, iid=serial, values=(model, serial, "—", "—", "—", "—"))

        if self._targets:
            self.tree.selection_set(next(iter(self._targets)))

        inspect_card = ttk.Frame(body, style="Panel.TFrame", padding=(12, 10))
        inspect_card.pack(fill=tk.X, pady=(10, 0))
        ttk.Label(inspect_card, text="Выбранный телефон", style="Header.Surface.TLabel").pack(anchor=tk.W, pady=(0, 6))

        network = ttk.Frame(inspect_card, style="Surface.TFrame")
        network.pack(fill=tk.X, pady=(0, 6))
        inspect = None
        if self._read_network is not None:
            inspect = ttk.Button(network, text="Wi-Fi, DNS, VPN", style="Surface.TButton", command=lambda: self._start("inspect"))
            inspect.pack(side=tk.RIGHT, padx=(8, 0), anchor=tk.N)
        self._network_summary = ttk.Label(network, style="Status.Surface.TLabel", anchor="w", justify=tk.LEFT, wraplength=660)
        self._network_summary.pack(side=tk.LEFT, fill=tk.X, expand=True)
        self.tree.bind("<<TreeviewSelect>>", self._show_target_summary, add="+")

        route = ttk.Frame(inspect_card, style="Surface.TFrame")
        route.pack(fill=tk.X)
        verify = None
        if self._verify_route is not None:
            verify = ttk.Button(route, text="Проверить маршрут…", style="Surface.TButton", command=lambda: self._start("route"))
            verify.pack(side=tk.RIGHT, padx=(8, 0), anchor=tk.N)
        self._route_summary = ttk.Label(route, style="Status.Surface.TLabel", anchor="w", justify=tk.LEFT, wraplength=620)
        self._route_summary.pack(side=tk.LEFT, fill=tk.X, expand=True)

        self.status = ttk.Label(body, style="Status.TLabel", anchor="w")
        self.status.pack(fill=tk.X, pady=(8, 8))

        actions = ttk.Frame(body)
        actions.pack(fill=tk.X)
        read = ttk.Button(actions, text="Обновить", command=lambda: self._start("read"))
        apply = ttk.Button(actions, text="Применить", style="Primary.TButton", command=lambda: self._start("apply"))
        clear = ttk.Button(actions, text="Сбросить", command=lambda: self._start("clear"))
        restore = ttk.Button(
            actions, text="Восстановить прежний", command=lambda: self._start("restore"),
        )
        for button in (read, apply, clear, restore):
            button.pack(side=tk.LEFT, padx=(0, 6))
        self._close = ttk.Button(actions, text="Закрыть", style="Quiet.TButton", command=self._request_close)
        self._close.pack(side=tk.RIGHT)
        self._cancel = ttk.Button(actions, text="Отменить оставшиеся", style="Danger.TButton", command=self._cancel_remaining)
        self._cancel.pack(side=tk.RIGHT, padx=6)
        self._cancel.state(["disabled"])
        self._controls = (self.entry, paste, self._saved_profile, save, read, apply, clear, restore)
        if pick is not None:
            self._controls += (pick,)
        if inspect is not None:
            self._controls += (inspect,)
        if verify is not None:
            self._controls += (verify,)
        self._show_target_summary()
        self._start("read")

    def _show_target_summary(self, _event: tk.Event | None = None) -> None:
        self._show_network_summary()
        self._show_route_summary()

    def _show_route_summary(self) -> None:
        selection = self.tree.selection()
        result = self._route_results.get(selection[0]) if selection else None
        if result is None:
            self._route_summary.configure(text="Маршрут браузера Android не проверен.")
        elif result.source_ip is None or result.observed_at is None:
            self._route_summary.configure(text=result.message)
        else:
            observed_at = result.observed_at.astimezone().strftime("%H:%M:%S")
            self._route_summary.configure(
                text=f"HTTPS из браузера Android · исходящий IP {result.source_ip} · {observed_at}",
            )

    def _show_network_summary(self, _event: tk.Event | None = None) -> None:
        selection = self.tree.selection()
        result = self._network_results.get(selection[0]) if selection else None
        if result is None:
            self._network_summary.configure(text="Wi-Fi, DNS и VPN не проверены.")
            return
        reading = result.snapshot
        if reading is None:
            self._network_summary.configure(text=result.message)
            return
        connectivity = reading.connectivity
        transport = {
            "WIFI": "Wi-Fi", "CELLULAR": "Мобильная сеть", "ETHERNET": "Ethernet",
            "VPN": "VPN", "BLUETOOTH": "Bluetooth", "NONE": "Нет сети по умолчанию",
        }.get(connectivity.default_transport, "Не проверено")
        if reading.wifi_connected is True:
            wifi = reading.wifi_ssid or "Подключён · имя сети недоступно"
        else:
            wifi = "Нет подключения" if reading.wifi_connected is False else "Не проверено"
        if connectivity.dns_servers is None:
            dns = "Не проверено"
        else:
            dns = ", ".join(connectivity.dns_servers) or "Список пуст"
        mode = {
            "off": "выкл.", "opportunistic": "авто", "hostname": "задан хост", "unset": "режим не задан",
        }.get(reading.private_dns_mode, "режим не прочитан")
        if connectivity.private_dns_active is True:
            mode += ", активен на этой сети"
        elif connectivity.private_dns_active is False:
            mode += ", неактивен на этой сети"
        vpn = {True: "Обнаружен", False: "В списке Android отсутствует", None: "Не проверено"}[connectivity.vpn]
        timestamp = reading.checked_at.astimezone().strftime("%H:%M:%S")
        self._network_summary.configure(text=(
            f"Сеть Android по умолчанию · {transport}   |   Wi-Fi · {wifi}   |   Проверено в {timestamp}\n"
            f"DNS сети · {dns}   |   Private DNS · {mode}   |   VPN · {vpn}"
        ))

    def _load_profiles(self) -> None:
        self._saved_endpoints = self._profiles.saved_proxy_profiles()
        self._saved_profile.configure(values=tuple(self._saved_endpoints))

    def _use_profile(self, _event: tk.Event) -> None:
        endpoint = self._saved_endpoints.get(self._saved_profile.get())
        if endpoint is not None:
            self.entry.delete(0, tk.END)
            self.entry.insert(0, endpoint)

    def _use_saved_proxy(self) -> None:
        if self._get_saved_proxy is not None and (endpoint := self._get_saved_proxy(self)) is not None:
            self._saved_profile.set("")
            self.entry.delete(0, tk.END)
            self.entry.insert(0, endpoint)

    def _save_profile(self) -> None:
        endpoint = self.entry.get().strip()
        if not validate_proxy_endpoint(endpoint):
            self.status.config(text="Введите HTTP-прокси в формате host:port.")
            return
        name = simpledialog.askstring("Сохранить профиль", "Имя профиля", parent=self)
        if name is None:
            return
        try:
            self._profiles.save_proxy_profile(name, endpoint)
            self._load_profiles()
        except sqlite3.IntegrityError:
            self.status.config(text="Профиль с таким именем уже существует.")
            return
        except (OSError, ValueError, sqlite3.Error):
            self.status.config(text="Не удалось сохранить профиль. Проверьте имя и доступ к журналу.")
            return
        self._saved_profile.set(name.strip())
        self.status.config(text="Профиль сохранён.")

    @property
    def is_writing(self) -> bool:
        return self._action in {"apply", "clear", "restore"}

    def _paste(self, _event: tk.Event | None = None) -> str:
        if self.entry.instate(["!disabled"]):
            try:
                value = self.clipboard_get().strip()
            except tk.TclError:
                return "break"
            self.entry.delete(0, tk.END)
            self.entry.insert(0, value)
        return "break"

    def _cancel_remaining(self) -> None:
        self._cancelled.set()
        self._cancel.state(["disabled"])
        message = "Отмена проверки…" if self._action == "route" else (
            "Отмена оставшихся действий. Ожидаем ответ на уже отправленный запрос…"
        )
        self.status.config(text=message)

    def _start(self, action: str) -> None:
        if self._action is not None:
            return
        endpoint = self.entry.get().strip() if action == "apply" else None
        if action == "apply" and not validate_proxy_endpoint(endpoint):
            self.status.config(text="Введите HTTP-прокси в формате host:port.")
            return
        if action in {"apply", "clear", "restore"} and (len(self._targets) > 1 or self._excluded):
            actions = {
                "apply": f"Применить прокси {endpoint}",
                "clear": "Сбросить прокси",
                "restore": "Восстановить прежний прокси",
            }
            targets = "\n".join(f"{model} · {serial}" for serial, model in self._targets.items())
            if self._excluded:
                targets += "\n\nПропущены: " + ", ".join(self._excluded)
            if not messagebox.askyesno(
                "Подтверждение для группы",
                f"{actions[action]} на перечисленных телефонах?",
                detail=targets, parent=self,
            ):
                return
        if action == "route":
            selected = self.tree.selection()
            verify_route = self._verify_route
            if verify_route is None or not selected:
                return
            serial = selected[0]
            ticket = simpledialog.askstring(
                "Проверка маршрута",
                f"{self._targets[serial]} · {serial}\n"
                "Вставьте одноразовый билет. Desktop откроет HTTPS-страницу на этом телефоне.",
                parent=self, show="*",
            )
            if not ticket:
                return
            self._route_results.pop(serial, None)
            self._show_route_summary()
            worker = partial(_check_route, verify_route, serial, ticket, self._results, self._cancelled)
        elif action == "inspect":
            selected = self.tree.selection()
            reader = self._read_network
            if reader is None or not selected:
                return
            worker = partial(_inspect_network, reader, selected[0], self._results)
        else:
            worker = partial(
                _run_action, self._run_action, action, endpoint, self._results, self._cancelled,
            )
        self._action = action
        self._cancelled.clear()
        for control in self._controls:
            control.state(["disabled"])
        if self.is_writing:
            self._close.state(["disabled"])
            self._route_results.clear()
            self._show_route_summary()
        self._cancel.configure(
            text="Отменить проверку" if action == "route" else "Отменить оставшиеся",
        )
        if action == "route" or (len(self._targets) > 1 and action != "inspect"):
            self._cancel.state(["!disabled"])
        self.status.config(text=ACTION_STATUS[action])
        Thread(target=worker, daemon=True).start()
        self._poll_timer = self.after(60, self._poll)

    def _poll(self) -> None:
        self._poll_timer = None
        try:
            results = self._results.get_nowait()
        except Empty:
            self._poll_timer = self.after(60, self._poll)
            return

        self._action = None
        self._cancel.state(["disabled"])
        for control in (*self._controls, self._close):
            control.state(["!disabled"])
        if isinstance(results, NetworkInspectionResult):
            self._network_results[results.serial] = results
            self._show_network_summary()
            self.status.config(text="Сетевое состояние прочитано." if results.snapshot else results.message)
            return
        if isinstance(results, RouteCheckResult):
            self._route_results[results.serial] = results
            self._show_route_summary()
            self.status.config(text=results.message)
            return
        if results is None:
            self.status.config(text="Не удалось выполнить запрос. Повторите действие.")
            return
        by_serial = {result.serial: result for result in results}
        done = 0
        unknown = 0
        for serial in self._targets:
            result = by_serial.get(serial)
            if result is None:
                message = "Ошибка. Нет результата для устройства."
            elif result.status == "unknown":
                message = result.message or "Исход неизвестен. Перечитайте настройки."
                unknown += 1
            elif result.status == "cancelled":
                message = result.message
            elif result.ok:
                message = result.message or "Готово."
                done += 1
            else:
                message = f"Ошибка. {result.message or 'Нет подробностей.'}"
            if result is not None:
                assigned = "Отключён" if result.assigned == ":0" else result.assigned or "—"
                observed = "Отключён" if result.observed == ":0" else result.observed or "—"
                checked = (
                    datetime.fromisoformat(result.checked_at).astimezone().strftime("%H:%M:%S")
                    if result.checked_at is not None else "—"
                )
                self.tree.set(serial, "assigned", assigned)
                self.tree.set(serial, "observed", observed)
                self.tree.set(serial, "checked", checked)
            self.tree.set(serial, "result", message)
        summary = f"Успешно на {done} из {len(self._targets)} устройств"
        if unknown:
            summary += f" · Исход неизвестен на {unknown}"
        self.status.config(text=summary)

    def _request_close(self) -> None:
        if not self.is_writing:
            self.destroy()

    def _on_destroy(self, event: tk.Event) -> None:
        if event.widget is self:
            self._cancelled.set()
            if self._poll_timer is not None:
                self.after_cancel(self._poll_timer)
                self._poll_timer = None
