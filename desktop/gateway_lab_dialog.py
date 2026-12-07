"""Репетиция управления выделенным шлюзом на синтетических клиентах."""

from __future__ import annotations

import tkinter as tk
from tkinter import messagebox, ttk

from desktop import scrolling, theme
from desktop.network_gateway import DevicePolicy, GatewayError, SimulatedLabGateway, TelemetrySnapshot


class GatewayLabDialog(tk.Toplevel):
    def __init__(self, parent: tk.Misc) -> None:
        super().__init__(parent)
        self.title("Шлюз стенда · Симуляция")
        self.transient(parent)
        self.minsize(720, 470)
        self.configure(background=theme.BACKGROUND)
        self.bind("<Escape>", lambda _e: self.destroy())
        self._gateway = SimulatedLabGateway()
        self._bindings: dict[str, str] = {}
        self._last_telemetry: dict[str, TelemetrySnapshot] = {}
        self._last_policy: dict[str, tuple[DevicePolicy, float]] = {}
        self._policy_version: int | None = None

        body = ttk.Frame(self, padding=16)
        body.pack(fill=tk.BOTH, expand=True)
        ttk.Label(body, text="Шлюз стенда · Симуляция", style="Title.TLabel").pack(anchor=tk.W)
        ttk.Label(body, text="Симуляция · Только тестовые телефоны и трафик", style="Status.TLabel").pack(anchor=tk.W, pady=(2, 0))

        size_row = ttk.Frame(body)
        size_row.pack(fill=tk.X, pady=(12, 8))
        ttk.Label(size_row, text="Телефонов").pack(side=tk.LEFT)
        self._size = ttk.Combobox(size_row, state="readonly", width=4, values=("1", "2", "20"))
        self._size.set("2")
        self._size.pack(side=tk.LEFT, padx=6)
        self._size.bind("<<ComboboxSelected>>", self._reset_lab)
        ttk.Label(size_row, text=f"Сеть · {self._gateway.authorized_network_id}", style="Status.TLabel").pack(side=tk.RIGHT)

        table = ttk.Frame(body, style="Panel.TFrame", padding=10)
        table.pack(fill=tk.BOTH, expand=True)
        self._phones = ttk.Treeview(
            table, columns=("client", "policy", "version"), show="tree headings", height=5, selectmode="browse",
        )
        self._phones.heading("#0", text="Телефон")
        self._phones.column("#0", width=145)
        for field, title, width in (
            ("client", "Клиент Wi-Fi", 145), ("policy", "Интернет", 160), ("version", "Версия", 70),
        ):
            self._phones.heading(field, text=title)
            self._phones.column(field, width=width)
        self._phones.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        self._phones.bind("<<TreeviewSelect>>", self._select_phone)
        scrolling.attach_scrollbar(self._phones)

        association = ttk.Frame(body)
        association.pack(fill=tk.X, pady=(10, 5))
        ttk.Label(association, text="Клиент Wi-Fi").pack(side=tk.LEFT, padx=(0, 5))
        self._client = ttk.Combobox(association, state="readonly", width=15)
        self._client.pack(side=tk.LEFT, padx=(0, 5))
        self._bind_button = ttk.Button(association, text="Подтвердить привязку", style="Primary.TButton", command=self._bind_selected)
        self._bind_button.pack(side=tk.LEFT)
        self._leave_button = ttk.Button(association, text="Уйти из сети", command=self._leave)
        self._leave_button.pack(side=tk.LEFT, padx=5)

        self._telemetry = ttk.Label(body, style="Status.TLabel", justify=tk.LEFT)
        self._telemetry.pack(fill=tk.X, pady=(4, 4))
        self._status = ttk.Label(body, style="Status.TLabel", wraplength=650)
        self._status.pack(fill=tk.X, pady=(2, 8))

        actions = ttk.Frame(body)
        actions.pack(fill=tk.X)
        self._block = ttk.Button(actions, text="Заблокировать интернет", style="Danger.TButton", command=lambda: self._change_policy(False))
        self._resume = ttk.Button(actions, text="Вернуть доступ", style="Primary.TButton", command=lambda: self._change_policy(True))
        self._block.pack(side=tk.LEFT, padx=(0, 5))
        self._resume.pack(side=tk.LEFT, padx=(0, 5))
        ttk.Button(actions, text="Тестовый трафик", command=self._generate).pack(side=tk.LEFT, padx=(0, 5))

        simulation = ttk.Frame(body)
        simulation.pack(fill=tk.X, pady=(8, 0))
        ttk.Button(simulation, text="Пропустить 31 с", command=self._advance).pack(side=tk.LEFT, padx=(0, 5))
        ttk.Button(simulation, text="Перезапустить шлюз", command=self._restart_gateway).pack(side=tk.LEFT)
        ttk.Button(simulation, text="Закрыть", style="Quiet.TButton", command=self.destroy).pack(side=tk.RIGHT)

        self._reset_lab()

    def _selected(self) -> str | None:
        selection = self._phones.selection()
        return selection[0] if selection else None

    def _reset_lab(self, _event: tk.Event | None = None) -> None:
        self._gateway = SimulatedLabGateway()
        self._bindings.clear()
        self._last_telemetry.clear()
        self._last_policy.clear()
        self._phones.delete(*self._phones.get_children())
        indices = range(1, int(self._size.get()) + 1)
        self._client.configure(values=tuple(f"CLIENT-{i:02}" for i in indices))
        for i in indices:
            self._phones.insert("", tk.END, iid=f"LAB-{i:02}", text=f"LAB-{i:02}")
        self._phones.selection_set("LAB-01")
        self._select_phone()
        self._status.configure(text="Выберите и подтвердите клиента Wi-Fi для каждого телефона.")

    def _select_phone(self, _event: tk.Event | None = None) -> None:
        self._client.set(self._bindings.get(self._selected(), ""))
        self._refresh()

    def _refresh(self) -> None:
        selected = self._selected()
        self._policy_version = None
        allow = None
        error = ""
        for serial in self._phones.get_children():
            client = self._bindings.get(serial)
            if client is None:
                self._phones.item(serial, values=("—", "Без привязки", "—"))
                continue
            try:
                self._gateway.get_identity(serial)
                policy = self._gateway.get_policy(serial)
            except GatewayError as exc:
                self._phones.item(serial, values=(client, "Не подтверждено", "—"))
                if serial == selected:
                    error = exc.message
                    previous = self._last_policy.get(serial)
                    if previous is not None:
                        old_policy, checked_at = previous
                        age = self._gateway.now() - checked_at
                        error += f" Последнее правило · {self._policy_label(old_policy)}, v{old_policy.version} · {age:.0f} с назад."

            else:
                allowed = policy.allow_internet and not policy.isolated
                self._last_policy[serial] = (policy, self._gateway.now())
                self._phones.item(serial, values=(client, self._policy_label(policy), policy.version))
                if serial == selected:
                    self._policy_version = policy.version
                    allow = allowed
        self._block.configure(state=tk.NORMAL if allow is True else tk.DISABLED)
        self._resume.configure(state=tk.NORMAL if allow is False else tk.DISABLED)
        self._leave_button.configure(state=tk.NORMAL if allow is not None else tk.DISABLED)
        self._bind_button.configure(state=tk.NORMAL if selected is not None else tk.DISABLED)
        if selected is not None:
            self._show_counters(selected)
        self._status.configure(text=error)

    @staticmethod
    def _policy_label(policy: DevicePolicy) -> str:
        return "Доступен" if policy.allow_internet and not policy.isolated else "Заблокирован"

    def _show_counters(self, serial: str) -> None:
        try:
            snapshot = self._gateway.get_telemetry(serial, allow_stale=True)
        except GatewayError:
            snapshot = self._last_telemetry.get(serial)
            stale = True
        else:
            self._last_telemetry[serial] = snapshot
            stale = snapshot.is_stale
        if snapshot is None:
            self._telemetry.configure(text="Счётчики появятся после подтверждения привязки.")
            return
        c = snapshot.counters
        now = self._gateway.now()
        activity = "—" if c.last_activity_at is None else f"{now - c.last_activity_at:.0f} с назад"
        freshness = "Устарели" if stale else "Актуальны"
        self._telemetry.configure(text=(
            f"Входящие · {c.ingress_bytes} Б / {c.ingress_packets} пак.     "
            f"Исходящие · {c.egress_bytes} Б / {c.egress_packets} пак.\n"
            f"IPv4 · {c.ipv4_bytes} Б / {c.ipv4_packets} пак.     "
            f"IPv6 · {c.ipv6_bytes} Б / {c.ipv6_packets} пак.\n"
            f"{freshness} · {now - c.telemetry_at:.0f} с     "
            f"Окно · с {c.window_started_at:.0f} с, поколение {c.generation}     "
            f"Активность · {activity}"
        ))

    def _bind_selected(self) -> None:
        serial, client = self._selected(), self._client.get()
        if serial is None or not client:
            self._status.configure(text="Выберите клиента Wi-Fi.")
            return
        current = self._bindings.get(serial)
        if current is not None and client != current:
            self._status.configure(text="Для репетиции с другой привязкой заново выберите размер парка.")
            self._client.set(current)
            return
        if any(other != serial and assigned == client for other, assigned in self._bindings.items()):
            self._status.configure(text="Клиент Wi-Fi уже связан с другим телефоном.")
            return
        self._gateway.bind_device(serial, client, self._gateway.authorized_network_id)
        self._bindings[serial] = client
        self._refresh()

    def _leave(self) -> None:
        serial = self._selected()
        if serial is not None and serial in self._bindings:
            self._gateway.bind_device(
                serial, self._bindings[serial], self._gateway.authorized_network_id, on_network=False,
            )
            self._refresh()

    def _change_policy(self, restore: bool) -> None:
        serial, version = self._selected(), self._policy_version
        if serial is None or version is None:
            return
        client = self._bindings[serial]
        operation = "Вернуть доступ" if restore else "Заблокировать интернет"
        if not messagebox.askyesno("Симуляция", f"{operation} для {serial} · {client}?", parent=self):
            return
        try:
            if restore:
                result = self._gateway.restore_policy(serial, version)
            else:
                result = self._gateway.apply_policy(serial, version, allow_internet=False)
            confirmed = self._gateway.get_policy(serial) == result
        except GatewayError as exc:
            self._refresh()
            self._status.configure(text=f"Изменение не подтверждено. {exc.message}")
        else:
            self._refresh()
            self._status.configure(text="Правило подтверждено чтением." if confirmed else "Изменение не подтверждено.")

    def _generate(self) -> None:
        for serial in self._bindings:
            try:
                self._gateway.record_traffic(serial, ip_version=4, transport="tcp", bytes_count=600)
                self._gateway.record_traffic(
                    serial, ip_version=6, transport="udp", bytes_count=240, direction="ingress",
                )
            except GatewayError:
                continue
        self._refresh()

    def _advance(self) -> None:
        self._gateway.advance_time(31)
        self._refresh()

    def _restart_gateway(self) -> None:
        self._gateway.restart()
        self._refresh()
