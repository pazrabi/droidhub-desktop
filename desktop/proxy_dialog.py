"""Диалог настройки системного HTTP-прокси Android."""

from __future__ import annotations

from collections.abc import Callable, Sequence
from queue import Empty, SimpleQueue
from threading import Thread
import tkinter as tk
from tkinter import ttk
from typing import Protocol


class ProxyResult(Protocol):
    @property
    def serial(self) -> str: ...

    @property
    def ok(self) -> bool: ...

    @property
    def message(self) -> str: ...


RunAction = Callable[[str, str | None], Sequence[ProxyResult]]
ACTION_STATUS = {
    "read": "Чтение настроек…",
    "apply": "Применение прокси…",
    "clear": "Сброс прокси…",
}


def _run_action(
    run: RunAction, action: str, endpoint: str | None,
    results: SimpleQueue[Sequence[ProxyResult] | None],
) -> None:
    try:
        results.put(run(action, endpoint))
    except Exception:
        results.put(None)


class USBProxyDialog(tk.Toplevel):
    def __init__(
        self, parent: tk.Misc, targets: Sequence[tuple[str, str]], run_action: RunAction,
    ) -> None:
        super().__init__(parent)
        self._run_action = run_action
        self._targets = dict(targets)
        self._results: SimpleQueue[Sequence[ProxyResult] | None] = SimpleQueue()
        self._action: str | None = None
        self._poll_timer: str | None = None

        self.title("HTTP-прокси Android")
        self.minsize(610, 300)
        self.transient(parent.winfo_toplevel())
        self.protocol("WM_DELETE_WINDOW", self._request_close)
        self.bind("<Destroy>", self._on_destroy, add="+")

        body = ttk.Frame(self, padding=12)
        body.pack(fill=tk.BOTH, expand=True)
        address = ttk.Frame(body)
        address.pack(fill=tk.X, pady=(0, 8))
        ttk.Label(address, text="Адрес и порт (host:port)").pack(side=tk.LEFT, padx=(0, 8))
        self.entry = ttk.Entry(address)
        self.entry.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=(0, 8))
        paste = ttk.Button(address, text="Вставить", command=self._paste)
        paste.pack(side=tk.LEFT)
        if self.tk.call("tk", "windowingsystem") == "aqua":
            self.entry.bind("<Command-v>", self._paste)

        table = ttk.Frame(body)
        table.pack(fill=tk.BOTH, expand=True)
        self.tree = ttk.Treeview(
            table, columns=("model", "serial", "result"), show="headings",
            height=min(8, max(2, len(self._targets))),
        )
        for column, title, width in (
            ("model", "Модель", 116), ("serial", "Серийный номер", 140), ("result", "Прокси", 330),
        ):
            self.tree.heading(column, text=title)
            self.tree.column(column, width=width, stretch=column == "result")
        scrollbar = ttk.Scrollbar(table, command=self.tree.yview)
        self.tree.config(yscrollcommand=scrollbar.set)
        scrollbar.pack(side=tk.RIGHT, fill=tk.Y)
        self.tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)

        for serial, model in self._targets.items():
            self.tree.insert("", tk.END, iid=serial, values=(model, serial, "—"))

        self.status = ttk.Label(body, anchor="w")
        self.status.pack(fill=tk.X, pady=8)

        actions = ttk.Frame(body)
        actions.pack(fill=tk.X)
        read = ttk.Button(actions, text="Обновить", command=lambda: self._start("read"))
        apply = ttk.Button(actions, text="Применить", style="Primary.TButton", command=lambda: self._start("apply"))
        clear = ttk.Button(actions, text="Сбросить", command=lambda: self._start("clear"))
        for button in (read, apply, clear):
            button.pack(side=tk.LEFT, padx=(0, 6))
        self._close = ttk.Button(actions, text="Закрыть", command=self._request_close)
        self._close.pack(side=tk.RIGHT)
        self._controls = (self.entry, paste, read, apply, clear)
        self._start("read")

    @property
    def is_writing(self) -> bool:
        return self._action in {"apply", "clear"}

    def _paste(self, _event: tk.Event | None = None) -> str:
        if self.entry.instate(["!disabled"]):
            try:
                value = self.clipboard_get().strip()
            except tk.TclError:
                return "break"
            self.entry.delete(0, tk.END)
            self.entry.insert(0, value)
        return "break"

    def _start(self, action: str) -> None:
        if self._action is not None:
            return
        endpoint = self.entry.get().strip() if action == "apply" else None
        if action == "apply" and not endpoint:
            self.status.config(text="Введите адрес прокси с портом.")
            return
        self._action = action
        for control in self._controls:
            control.state(["disabled"])
        if self.is_writing:
            self._close.state(["disabled"])
        self.status.config(text=ACTION_STATUS[action])
        Thread(
            target=_run_action, args=(self._run_action, action, endpoint, self._results), daemon=True,
        ).start()
        self._poll_timer = self.after(60, self._poll)

    def _poll(self) -> None:
        self._poll_timer = None
        try:
            results = self._results.get_nowait()
        except Empty:
            self._poll_timer = self.after(60, self._poll)
            return

        self._action = None
        for control in (*self._controls, self._close):
            control.state(["!disabled"])
        if results is None:
            self.status.config(text="Не удалось выполнить запрос. Повторите действие.")
            return
        by_serial = {result.serial: result for result in results}
        done = 0
        for serial in self._targets:
            result = by_serial.get(serial)
            if result is None:
                message = "Ошибка. Нет результата для устройства."
            elif result.ok:
                message = result.message or "Готово."
                done += 1
            else:
                message = f"Ошибка. {result.message or 'Нет подробностей.'}"
            self.tree.set(serial, "result", message)
        self.status.config(text=f"Успешно на {done} из {len(self._targets)} устройств")

    def _request_close(self) -> None:
        if not self.is_writing:
            self.destroy()

    def _on_destroy(self, event: tk.Event) -> None:
        if event.widget is self and self._poll_timer is not None:
            self.after_cancel(self._poll_timer)
            self._poll_timer = None
