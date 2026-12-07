"""Диалог управления группами телефонов."""

from __future__ import annotations

import tkinter as tk
from tkinter import messagebox, ttk
from typing import TYPE_CHECKING

from desktop import scrolling, theme
from desktop.device_groups import DeviceGroupError
from desktop.edit_shortcuts import bind_edit_shortcuts

if TYPE_CHECKING:
    from desktop.park_view import ParkView
    from desktop.preview_grid import PreviewGrid


def _ask_group_name(parent: tk.Misc, title: str, prompt: str, *, initialvalue: str = "") -> str | None:
    """Тёмный модальный диалог ввода названия группы вместо системного simpledialog."""
    win = tk.Toplevel(parent)
    win.title(title)
    win.transient(parent)
    win.configure(background=theme.BACKGROUND)
    win.resizable(False, False)
    result: dict[str, str | None] = {"value": None}

    body = ttk.Frame(win, padding=16)
    body.pack(fill=tk.BOTH, expand=True)
    ttk.Label(body, text=prompt, style="Header.TLabel").pack(anchor=tk.W, pady=(0, 8))

    var = tk.StringVar(win, value=initialvalue)
    entry = ttk.Entry(body, textvariable=var, width=32, style="Search.TEntry")
    entry.pack(fill=tk.X, pady=(0, 12))
    bind_edit_shortcuts(entry)
    entry.select_range(0, tk.END)

    def submit(_event: tk.Event | None = None) -> None:
        result["value"] = var.get()
        win.destroy()

    btns = ttk.Frame(body)
    btns.pack(fill=tk.X)
    ttk.Button(btns, text="Отмена", style="Quiet.TButton", command=win.destroy).pack(side=tk.RIGHT, padx=(8, 0))
    ttk.Button(btns, text="Сохранить", style="Primary.TButton", command=submit).pack(side=tk.RIGHT)

    win.bind("<Return>", submit)
    win.bind("<Escape>", lambda _e: win.destroy())
    win.grab_set()
    entry.focus_set()
    win.wait_window()
    return result["value"]


class GroupManagerDialog(tk.Toplevel):
    """Диалог «Управление группами» в «Парке».

    Обеспечивает:
    - создание группы из отмеченных в Парке телефонов;
    - переименование группы;
    - изменение состава группы (сохранение отмеченных);
    - удаление группы с явным подтверждением;
    - отображение точных serial и локальных имен устройств;
    - вывод причины ошибки чтения/записи рядом с действиями.
    """

    def __init__(self, master: ParkView | PreviewGrid) -> None:
        super().__init__(master)
        self.park_view = master
        self.title("Управление группами")
        self.geometry("650x380")
        self.minsize(650, 320)
        try:
            self.transient(master.winfo_toplevel())
        except Exception:
            pass
        try:
            self.grab_set()
        except Exception:
            pass

        self.bind("<Escape>", lambda _e: self.destroy())
        self.configure(background=theme.BACKGROUND)

        # Верхний заголовок
        header = ttk.Frame(self, padding=(14, 12, 14, 8))
        header.pack(fill=tk.X)
        ttk.Label(
            header,
            text="Сохранённые группы телефонов",
            style="Title.TLabel",
        ).pack(side=tk.LEFT)

        # Основная область: слева группы, справа состав
        panes = ttk.Frame(self, padding=(14, 4, 14, 8))
        panes.pack(fill=tk.BOTH, expand=True)

        left_frame = ttk.Frame(panes, style="Panel.TFrame", padding=10)
        left_frame.pack(side=tk.LEFT, fill=tk.BOTH, expand=True, padx=(0, 8))
        ttk.Label(left_frame, text="Группы", style="Header.Surface.TLabel").pack(anchor=tk.W, pady=(0, 6))

        self.group_listbox = tk.Listbox(
            left_frame,
            selectmode=tk.SINGLE,
            exportselection=False,
            font=theme.BODY_FONT,
            bg=theme.SURFACE,
            fg=theme.TEXT,
            selectbackground=theme.SELECTED,
            selectforeground=theme.TEXT,
            relief=tk.FLAT,
            highlightthickness=0,
            bd=0,
        )
        self.group_listbox.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrolling.attach_scrollbar(self.group_listbox)
        self.group_listbox.bind("<<ListboxSelect>>", self._on_group_selected)

        right_frame = ttk.Frame(panes, style="Panel.TFrame", padding=10)
        right_frame.pack(side=tk.RIGHT, fill=tk.BOTH, expand=True, padx=(8, 0))
        ttk.Label(right_frame, text="Состав выбранной группы", style="Header.Surface.TLabel").pack(anchor=tk.W, pady=(0, 6))

        self.members_tree = ttk.Treeview(
            right_frame,
            columns=("name", "serial"),
            show="headings",
            selectmode="none",
        )
        self.members_tree.heading("name", text="Имя / Модель", anchor=tk.W)
        self.members_tree.heading("serial", text="ID (Serial)", anchor=tk.W)
        self.members_tree.column("name", width=140, minwidth=100, anchor=tk.W)
        self.members_tree.column("serial", width=120, minwidth=80, anchor=tk.W)
        self.members_tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        scrolling.attach_scrollbar(self.members_tree)

        # Нижняя панель действий
        btn_bar = ttk.Frame(self, padding="10 6 10 4")
        btn_bar.pack(fill=tk.X)

        self.btn_create = ttk.Button(
            btn_bar,
            text="Создать из отмеченных…",
            style="Primary.TButton",
            command=self._on_create,
        )
        self.btn_create.pack(side=tk.LEFT, padx=(0, 6))

        self.btn_rename = ttk.Button(
            btn_bar,
            text="Переименовать…",
            style="Quiet.TButton",
            command=self._on_rename,
        )
        self.btn_rename.pack(side=tk.LEFT, padx=(0, 6))

        self.btn_update = ttk.Button(
            btn_bar,
            text="Изменить состав…",
            style="Quiet.TButton",
            command=self._on_update,
        )
        self.btn_update.pack(side=tk.LEFT, padx=(0, 6))

        self.btn_delete = ttk.Button(
            btn_bar,
            text="Удалить",
            style="Quiet.TButton",
            command=self._on_delete,
        )
        self.btn_delete.pack(side=tk.LEFT, padx=(0, 6))

        btn_close = ttk.Button(
            btn_bar,
            text="Закрыть",
            style="TButton",
            command=self.destroy,
        )
        btn_close.pack(side=tk.RIGHT)

        # Строка статуса / ошибки
        self.lbl_status = ttk.Label(
            self,
            text="",
            style="Warning.TLabel",
            font=theme.SMALL_FONT,
            padding="10 0 10 8",
        )
        self.lbl_status.pack(fill=tk.X)

        self._refresh_groups()

    def _refresh_groups(self, select_name: str | None = None) -> None:
        """Обновляет список групп и выделяет указанную или текущую группу."""
        self.lbl_status.configure(text="")
        groups = self.park_view.get_groups()
        self.group_listbox.delete(0, tk.END)

        names = sorted(groups.keys())
        target_index = -1
        for idx, name in enumerate(names):
            self.group_listbox.insert(tk.END, name)
            if select_name and name == select_name:
                target_index = idx

        if names:
            if target_index >= 0:
                self.group_listbox.selection_set(target_index)
                self.group_listbox.see(target_index)
            else:
                self.group_listbox.selection_set(0)
            self._render_selected_group_members()
        else:
            self._clear_members()

    def _get_selected_group_name(self) -> str | None:
        sel = self.group_listbox.curselection()
        if not sel:
            return None
        return self.group_listbox.get(sel[0])

    def _on_group_selected(self, _event: tk.Event | None = None) -> None:
        self._render_selected_group_members()

    def _render_selected_group_members(self) -> None:
        self._clear_members()
        group_name = self._get_selected_group_name()
        if not group_name:
            return

        groups = self.park_view.get_groups()
        serials = groups.get(group_name, ())
        for serial in serials:
            dev = self.park_view.get_device(serial)
            dev_name = (dev.name or dev.model or serial) if dev else serial
            self.members_tree.insert("", tk.END, values=(dev_name, serial))

    def _clear_members(self) -> None:
        for item in self.members_tree.get_children():
            self.members_tree.delete(item)

    def _on_create(self) -> None:
        selected = self.park_view.selected_device_ids()
        if not selected:
            messagebox.showinfo(
                "Создать группу",
                "Отметьте телефоны в «Парке», чтобы создать из них группу.",
                parent=self,
            )
            return
        name = _ask_group_name(self, "Создать группу", "Название новой группы:")
        if not name:
            return
        try:
            self.park_view.create_group_from_selected(name)
            self._refresh_groups(select_name=name.strip())
        except DeviceGroupError as exc:
            self.lbl_status.configure(text=f"⚠ {exc}")

    def _on_rename(self) -> None:
        group = self._get_selected_group_name()
        if not group:
            messagebox.showinfo("Переименовать группу", "Выберите группу в списке.", parent=self)
            return
        new_name = _ask_group_name(
            self,
            "Переименовать группу",
            "Новое название группы:",
            initialvalue=group,
        )
        if not new_name or new_name.strip() == group:
            return
        try:
            self.park_view.rename_group(group, new_name.strip())
            self._refresh_groups(select_name=new_name.strip())
        except DeviceGroupError as exc:
            self.lbl_status.configure(text=f"⚠ {exc}")

    def _on_update(self) -> None:
        group = self._get_selected_group_name()
        if not group:
            messagebox.showinfo("Изменить состав", "Выберите группу в списке.", parent=self)
            return
        selected = self.park_view.selected_device_ids()
        if not selected:
            messagebox.showinfo(
                "Изменить состав",
                "Отметьте нужные телефоны в «Парке», затем нажмите «Изменить состав».",
                parent=self,
            )
            return
        if not messagebox.askyesno(
            "Изменить состав",
            f"Заменить состав группы «{group}» на отмеченные в «Парке» ({len(selected)} телефонов)?",
            parent=self,
        ):
            return
        try:
            self.park_view.update_group_members(group, selected)
            self._refresh_groups(select_name=group)
        except DeviceGroupError as exc:
            self.lbl_status.configure(text=f"⚠ {exc}")

    def _on_delete(self) -> None:
        group = self._get_selected_group_name()
        if not group:
            messagebox.showinfo("Удалить группу", "Выберите группу в списке.", parent=self)
            return
        if not messagebox.askyesno(
            "Удалить группу",
            f"Удалить группу «{group}» безвозвратно?",
            parent=self,
        ):
            return
        try:
            self.park_view.delete_group(group)
            self._refresh_groups()
        except DeviceGroupError as exc:
            self.lbl_status.configure(text=f"⚠ {exc}")
