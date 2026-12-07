"""Folders, records and secure editing for DroidHub's local vault."""

from __future__ import annotations

import tkinter as tk
from collections.abc import Callable
from tkinter import messagebox, simpledialog, ttk

from desktop import theme
from desktop.edit_shortcuts import bind_edit_shortcuts
from desktop.vault_store import (
    ACCOUNT_FOLDERS,
    FOLDERS,
    PROXY,
    VaultEntry,
    VaultError,
    VaultStore,
)

_ACCOUNT_FIELDS = (
    ("login", "Логин или email"),
    ("password", "Пароль"),
    ("recovery_email", "Почта для восстановления"),
    ("profile_url", "Ссылка на профиль"),
)
_PROXY_FIELDS = (("proxy_url", "Ссылка или host:port"),)
_PRIVATE_FIELDS = {"password", "proxy_url"}


class VaultView(ttk.Frame):
    def __init__(self, parent: tk.Misc, *, store: VaultStore) -> None:
        super().__init__(parent, padding=(18, 12))
        self.store = store
        self._active = False
        self._entries: dict[str, VaultEntry] = {}
        self._revealed = True

        top = ttk.Frame(self)
        top.pack(fill=tk.X, pady=(0, 10))
        ttk.Label(top, text="Хранилище", style="Title.TLabel").pack(side=tk.LEFT)
        self.new_button = ttk.Button(top, text="Новая запись", style="Primary.TButton", command=self._new)
        self.new_button.pack(side=tk.RIGHT)

        columns = ttk.Panedwindow(self, orient=tk.HORIZONTAL)
        columns.pack(fill=tk.BOTH, expand=True)
        folders = ttk.Frame(columns, padding=(8, 6, 10, 8), width=150)
        items = ttk.Frame(columns, padding=(10, 6), width=220)
        detail = ttk.Frame(columns, padding=(12, 6))
        columns.add(folders, weight=0)
        columns.add(items, weight=1)
        columns.add(detail, weight=2)

        ttk.Label(folders, text="Папки", style="Header.TLabel").pack(anchor=tk.W, pady=(0, 8))
        self.folders = ttk.Treeview(folders, show="tree", selectmode="browse", height=8)
        self.folders.column("#0", width=145, minwidth=90)
        self.folders.insert("", "end", iid=PROXY, text=FOLDERS[PROXY])
        self.folders.insert("", "end", iid="accounts", text="Аккаунты", open=True)
        for folder, label in ACCOUNT_FOLDERS.items():
            self.folders.insert("accounts", "end", iid=folder, text=label)
        self.folders.pack(fill=tk.BOTH, expand=True)
        self.folders.selection_set(PROXY)
        self.folders.bind("<<TreeviewSelect>>", self._folder_selected)

        self.folder_title = ttk.Label(items, text=FOLDERS[PROXY], style="Header.TLabel")
        self.folder_title.pack(anchor=tk.W, pady=(0, 8))
        list_frame = ttk.Frame(items)
        list_frame.pack(fill=tk.BOTH, expand=True)
        self.records = ttk.Treeview(list_frame, show="tree", selectmode="browse")
        self.records.column("#0", width=195, minwidth=95)
        scroll = ttk.Scrollbar(list_frame, orient=tk.VERTICAL, command=self.records.yview)
        self.records.configure(yscrollcommand=scroll.set)
        scroll.pack(side=tk.RIGHT, fill=tk.Y)
        self.records.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        self.records.bind("<<TreeviewSelect>>", self._record_selected)
        self.records.bind("<Double-1>", self._edit_clicked)
        self.records.bind("<Return>", self._edit_clicked)

        self.entry_title = ttk.Label(detail, text="Выберите запись", style="Header.TLabel", wraplength=350)
        self.entry_title.pack(fill=tk.X, pady=(0, 8))
        self.details = tk.Text(
            detail, height=8, width=25, wrap="word", bg=theme.RECESS, fg=theme.TEXT, relief=tk.FLAT,
            padx=12, pady=12, highlightthickness=1, highlightbackground=theme.BORDER_SUBTLE, state="disabled",
        )
        self.details.tag_configure("label", foreground=theme.MUTED)
        bind_edit_shortcuts(self.details)
        self.details.pack(fill=tk.BOTH, expand=True)
        actions = ttk.Frame(detail)
        actions.pack(fill=tk.X, pady=(10, 0))
        self.reveal_button = ttk.Button(actions, text="Скрыть", command=self._toggle_reveal)
        self.reveal_button.pack(side=tk.LEFT)
        self.edit_button = ttk.Button(actions, text="Изменить", command=self._edit)
        self.edit_button.pack(side=tk.LEFT, padx=6)
        self.copy_id_button = ttk.Button(actions, text="Копировать ID", command=self._copy_account_id)
        self.copy_id_button.pack(side=tk.LEFT)
        self.delete_button = ttk.Button(actions, text="Удалить", command=self._delete, style="Danger.TButton")
        self.delete_button.pack(side=tk.RIGHT)
        status_bar = ttk.Frame(self)
        status_bar.pack(fill=tk.X, pady=(8, 0))
        self.status = ttk.Label(status_bar, style="Status.TLabel", wraplength=500)
        self.status.pack(side=tk.LEFT, fill=tk.X, expand=True)
        self.retry_button = ttk.Button(status_bar, text="Повторить загрузку", command=self.refresh)
        self._show_entry()

    def activate(self) -> None:
        if not self._active:
            self._active = True
            self.refresh()

    def deactivate(self) -> None:
        self._active = False
        self._entries.clear()
        self.records.delete(*self.records.get_children())
        self._show_entry()

    def _folder(self) -> str:
        selected = self.folders.selection()
        return selected[0] if selected else PROXY

    def _entry(self) -> VaultEntry | None:
        selection = self.records.selection()
        return self._entries.get(selection[0]) if selection else None

    def _folder_selected(self, _event: tk.Event) -> None:
        if self._active:
            self.refresh()

    def _copy_account_id(self) -> None:
        entry = self._entry()
        if entry is not None and entry.folder in ACCOUNT_FOLDERS:
            try:
                self.clipboard_clear()
                self.clipboard_append(entry.id)
            except tk.TclError:
                self.status.configure(text="Не удалось скопировать ID.", style="Danger.TLabel")
            else:
                self.status.configure(text="ID скопирован.", style="Status.TLabel")

    def _record_selected(self, _event: tk.Event) -> None:
        self._show_entry()

    def refresh(self, select: str | None = None) -> None:
        folder = self._folder()
        self.records.delete(*self.records.get_children())
        self._entries.clear()
        self.folder_title.configure(text=FOLDERS.get(folder, "Аккаунты"))
        self.new_button.state(["!disabled"] if folder in FOLDERS and self.store.available else ["disabled"])
        text, style = "Выберите папку аккаунтов.", "Status.TLabel"
        try:
            entries_by_folder = self.store.folders()
            self.retry_button.pack_forget()
            for key, label in FOLDERS.items():
                self.folders.item(key, text=f"{label} ({len(entries_by_folder[key])})")
            account_count = sum(len(entries_by_folder[key]) for key in ACCOUNT_FOLDERS)
            self.folders.item("accounts", text=f"Аккаунты ({account_count})")
            if folder in FOLDERS:
                self._entries = {entry.id: entry for entry in entries_by_folder[folder]}
                for entry in self._entries.values():
                    self.records.insert("", "end", iid=entry.id, text=entry.title)
                if select in self._entries:
                    self.records.selection_set(select)
                    self.records.see(select)
                text = "" if self._entries else "В этой папке пока нет записей."
        except VaultError as exc:
            text, style = str(exc), "Danger.TLabel"
            self.new_button.state(["disabled"])
            for key, label in FOLDERS.items():
                self.folders.item(key, text=label)
            self.folders.item("accounts", text="Аккаунты")
            self.retry_button.pack(side=tk.RIGHT)
        self.status.configure(text=text, style=style)
        self._show_entry()

    def _show_entry(self) -> None:
        entry = self._entry()
        self.entry_title.configure(text=entry.title if entry else "Выберите запись")
        for button in (self.reveal_button, self.edit_button, self.delete_button):
            button.state(["!disabled"] if entry else ["disabled"])
        self.copy_id_button.state(["!disabled"] if entry and entry.folder in ACCOUNT_FOLDERS else ["disabled"])
        self.reveal_button.configure(text="Скрыть" if self._revealed else "Показать")
        self.details.configure(state="normal")
        self.details.delete("1.0", "end")
        if entry:
            fields = _PROXY_FIELDS if entry.folder == PROXY else _ACCOUNT_FIELDS
            for key, label in (*fields, ("notes", "Заметки")):
                value = getattr(entry, key)
                if value:
                    shown = "••••••••" if key in _PRIVATE_FIELDS and not self._revealed else value
                    self.details.insert("end", label + "\n", "label")
                    self.details.insert("end", shown + "\n\n")
        self.details.configure(state="disabled")

    def _toggle_reveal(self) -> None:
        self._revealed = not self._revealed
        self._show_entry()

    def _new(self) -> None:
        _EntryDialog(self, self.store, self._folder(), on_saved=self.refresh, show_private=self._revealed)

    def _edit_clicked(self, _event: tk.Event) -> str:
        self._edit()
        return "break"

    def _edit(self) -> None:
        entry = self._entry()
        if entry:
            _EntryDialog(self, self.store, entry.folder, previous=entry, on_saved=self.refresh, show_private=self._revealed)

    def _delete(self) -> None:
        entry = self._entry()
        if not entry or not messagebox.askyesno("Хранилище", "Удалить выбранную запись?", parent=self):
            return
        try:
            self.store.delete(entry)
        except VaultError as exc:
            messagebox.showerror("Хранилище", str(exc), parent=self)
            return
        self.refresh()


class _EntryDialog(tk.Toplevel):
    def __init__(
        self, parent: tk.Misc, store: VaultStore, folder: str, *,
        on_saved: Callable[[str], None], previous: VaultEntry | None = None, show_private: bool = True,
    ) -> None:
        super().__init__(parent)
        self._store = store
        self._folder = folder
        self._previous = previous
        self._on_saved = on_saved
        self.title(f"{FOLDERS[folder]} · {'Изменить запись' if previous else 'Новая запись'}")
        self.transient(parent.winfo_toplevel())
        self.minsize(520, 350)
        self.configure(background=theme.BACKGROUND)
        self.bind("<Escape>", lambda _event: self.destroy())

        body = ttk.Frame(self, padding=18)
        body.pack(fill=tk.BOTH, expand=True)
        body.columnconfigure(1, weight=1)
        fields = (("title", "Название"), *(_PROXY_FIELDS if folder == PROXY else _ACCOUNT_FIELDS))
        self._inputs: dict[str, ttk.Entry] = {}
        self._secrets: list[ttk.Entry] = []
        for row, (key, label) in enumerate(fields):
            ttk.Label(body, text=label).grid(row=row, column=0, sticky=tk.W, padx=(0, 14), pady=4)
            secret = key in _PRIVATE_FIELDS
            widget = ttk.Entry(body, show="•" if secret and not show_private else "")
            bind_edit_shortcuts(widget)
            widget.insert(0, getattr(previous, key, ""))
            widget.grid(row=row, column=1, sticky="ew", pady=4)
            self._inputs[key] = widget
            if secret:
                self._secrets.append(widget)
                widget.bind("<<Copy>>", self._guard_masked_selection)
                widget.bind("<<Cut>>", self._guard_masked_selection)

        row = len(fields)
        self._shown = tk.BooleanVar(master=self, value=show_private)
        self._visibility_button = ttk.Button(body, command=self._toggle_reveal)
        self._visibility_button.grid(row=row, column=1, sticky=tk.W, pady=4)
        self._reveal()
        ttk.Label(body, text="Заметки").grid(row=row + 1, column=0, sticky=tk.NW, pady=4)
        self._notes = tk.Text(
            body, height=4, width=35, wrap="word", bg=theme.RECESS, fg=theme.TEXT,
            relief=tk.FLAT, padx=6, pady=6, insertbackground=theme.TEXT,
        )
        self._notes.insert("1.0", getattr(previous, "notes", ""))
        bind_edit_shortcuts(self._notes)
        self._notes.grid(row=row + 1, column=1, sticky="nsew", pady=4)
        body.rowconfigure(row + 1, weight=1)
        buttons = ttk.Frame(body)
        buttons.grid(row=row + 2, column=1, sticky=tk.E, pady=(12, 0))
        ttk.Button(buttons, text="Отмена", command=self.destroy).pack(side=tk.LEFT, padx=(0, 8))
        ttk.Button(buttons, text="Сохранить", style="Primary.TButton", command=self._save).pack(side=tk.LEFT)
        self.grab_set()
        self._inputs["title"].focus_set()

    def _toggle_reveal(self) -> None:
        self._shown.set(not self._shown.get())
        self._reveal()

    def _reveal(self) -> None:
        self._visibility_button.configure(text="Скрыть" if self._shown.get() else "Показать")
        for widget in self._secrets:
            widget.configure(show="" if self._shown.get() else "•")

    @staticmethod
    def _guard_masked_selection(event: tk.Event) -> str | None:
        return "break" if event.widget.cget("show") else None

    def _save(self) -> None:
        values = {name: widget.get() for name, widget in self._inputs.items()}
        for key in values.keys() - {"password"}:
            values[key] = values[key].strip()
        values["notes"] = self._notes.get("1.0", "end-1c")
        try:
            entry = self._store.save(self._folder, previous=self._previous, **values)
        except VaultError as exc:
            messagebox.showerror("Хранилище", str(exc), parent=self)
            return
        self.destroy()
        self._on_saved(entry.id)


class _VaultPicker(simpledialog.Dialog):
    def __init__(self, parent: tk.Misc, entries: list[VaultEntry], *, title: str) -> None:
        self._entries = entries
        super().__init__(parent, title)

    def body(self, master: tk.Misc) -> tk.Listbox:
        body = ttk.Frame(master, padding=(12, 10))
        body.pack(fill=tk.BOTH, expand=True)
        self._list = tk.Listbox(
            body, bg=theme.RECESS, fg=theme.TEXT, selectbackground=theme.SELECTED, exportselection=False,
            height=min(len(self._entries), 8), width=48,
        )
        scroll = ttk.Scrollbar(body, orient=tk.VERTICAL, command=self._list.yview)
        scroll.pack(side=tk.RIGHT, fill=tk.Y)
        self._list.configure(yscrollcommand=scroll.set)
        for entry in self._entries:
            label = entry.title if entry.folder == PROXY else f"{FOLDERS[entry.folder]} · {entry.title}"
            self._list.insert("end", label)
        self._list.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        self._list.selection_set(0)
        self._list.bind("<Double-1>", self.ok)
        return self._list

    def apply(self) -> None:
        selected = self._list.curselection()
        if selected:
            self.result = self._entries[selected[0]].id


def _choose_value(
    parent: tk.Misc, store: VaultStore, *,
    load: Callable[[], list[VaultEntry]], value: Callable[[VaultEntry], str | None],
    title: str, empty_message: str,
) -> str | None:
    prior_grab = parent.grab_current()
    try:
        entries = [entry for entry in load() if value(entry) is not None]
        if not entries:
            messagebox.showinfo("Хранилище", empty_message, parent=parent)
            return None
        selected_id = _VaultPicker(parent, entries, title=title).result
        if selected_id is not None:
            entry = store.get(selected_id)
            selected = value(entry) if entry is not None else None
            if selected is not None:
                return selected
            raise VaultError("Запись изменилась. Выберите её заново.")
    except VaultError as exc:
        messagebox.showerror("Хранилище", str(exc), parent=parent)
    finally:
        if prior_grab is not None and prior_grab.winfo_exists():
            prior_grab.grab_set()
    return None


def choose_account(parent: tk.Misc, store: VaultStore) -> str | None:
    return _choose_value(
        parent, store, load=store.list_accounts,
        value=lambda entry: entry.id if entry.folder in ACCOUNT_FOLDERS and entry.login else None,
        title="Аккаунт из Хранилища", empty_message="Нет сохранённых аккаунтов с логином.",
    )


def choose_http_proxy(parent: tk.Misc, store: VaultStore) -> str | None:
    return _choose_value(
        parent, store, load=lambda: store.list_entries(PROXY), value=VaultEntry.http_endpoint,
        title="HTTP-прокси Android из Хранилища",
        empty_message="Для этого поля нужен HTTP-прокси без авторизации в формате host:port.",
    )


def choose_vless_proxy(parent: tk.Misc, store: VaultStore) -> str | None:
    return _choose_value(
        parent, store, load=lambda: store.list_entries(PROXY), value=VaultEntry.vless_uri,
        title="VLESS из Хранилища", empty_message="Нет сохранённых ссылок vless:// с адресом и портом.",
    )
