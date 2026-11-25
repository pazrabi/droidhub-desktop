"""Управление сохранёнными группами в USB-сетке."""

from collections.abc import Callable, Sequence
import tkinter as tk
from tkinter import messagebox, simpledialog, ttk

from desktop.device_groups import DeviceGroupError, DeviceGroupStore


class DeviceGroupPanel(ttk.Frame):
    """Панель сохраняет и восстанавливает выбор устройств."""

    def __init__(
        self,
        master: tk.Misc,
        *,
        store: DeviceGroupStore,
        get_selected: Callable[[], Sequence[str]],
        select_serials: Callable[[Sequence[str]], None],
    ) -> None:
        super().__init__(master, style="Surface.TFrame")
        self._store = store
        self._get_selected = get_selected
        self._select_serials = select_serials
        self._groups: dict[str, tuple[str, ...]] = {}

        ttk.Label(self, text="Сохранённые группы", style="Status.Surface.TLabel").pack(anchor=tk.W)
        self._combobox = ttk.Combobox(self, state="readonly", width=16, postcommand=self._refresh)
        self._combobox.pack(fill=tk.X, pady=(3, 4))
        self._combobox.bind("<<ComboboxSelected>>", self._update_buttons)

        actions = ttk.Frame(self, style="Surface.TFrame")
        actions.pack(fill=tk.X)
        self._select = ttk.Button(actions, text="Выбрать", style="Surface.Compact.TButton", command=self._apply)
        self._select.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=(0, 2))
        self._delete = ttk.Button(actions, text="Удалить", style="Surface.Compact.TButton", command=self._remove)
        self._delete.pack(side=tk.LEFT, fill=tk.X, expand=True, padx=(2, 0))
        ttk.Button(self, text="Сохранить выбор…", style="Surface.Compact.TButton", command=self._save).pack(fill=tk.X, pady=(4, 0))
        self._status = ttk.Label(self, style="Warning.TLabel", wraplength=190)
        self._refresh()

    def _refresh(self, preferred_name: str | None = None) -> None:
        name = self._combobox.get() if preferred_name is None else preferred_name
        try:
            self._groups = self._store.list_groups()
        except DeviceGroupError as exc:
            self._groups = {}
            self._status.configure(text=str(exc))
            self._status.pack(fill=tk.X, pady=(4, 0))
        else:
            self._status.pack_forget()
        self._combobox.configure(values=tuple(self._groups))
        self._combobox.set(name if name in self._groups else "")
        self._update_buttons()

    def _update_buttons(self, _event=None) -> None:
        state = ["!disabled"] if self._combobox.get() in self._groups else ["disabled"]
        self._select.state(state)
        self._delete.state(state)

    def _apply(self) -> None:
        self._refresh()
        serials = self._groups.get(self._combobox.get())
        if serials is not None:
            self._select_serials(serials)

    def _save(self) -> None:
        selected = self._get_selected()
        if not selected:
            messagebox.showinfo("Сохранённые группы", "Отметьте видимые готовые устройства.", parent=self)
            return
        name = simpledialog.askstring("Сохранить группу", "Название группы", parent=self)
        if name is None:
            return
        try:
            self._store.create(name, selected)
        except DeviceGroupError as exc:
            messagebox.showerror("Сохранённые группы", str(exc), parent=self)
        else:
            self._refresh(name.strip())

    def _remove(self) -> None:
        name = self._combobox.get()
        if name not in self._groups:
            return
        if not messagebox.askyesno("Удалить группу", f"Удалить группу «{name}»?", parent=self):
            return
        try:
            self._store.delete(name)
        except DeviceGroupError as exc:
            messagebox.showerror("Сохранённые группы", str(exc), parent=self)
        else:
            self._refresh("")
