"""Диалог управления группами телефонов."""

from __future__ import annotations

import tkinter as tk
from tkinter import messagebox, simpledialog, ttk
from typing import TYPE_CHECKING

from desktop import theme
from desktop.device_groups import DeviceGroupError

if TYPE_CHECKING:
    from desktop.park_view import ParkView
    from desktop.preview_grid import PreviewGrid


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

        # Верхний заголовок
        header = ttk.Frame(self, padding="10 8 10 4")
        header.pack(fill=tk.X)
        ttk.Label(
            header,
            text="Сохранённые группы телефонов",
            font=theme.BOLD_FONT,
            style="Header.TLabel",
        ).pack(side=tk.LEFT)

        # Основная область: слева группы, справа состав
        panes = ttk.Frame(self, padding="10 4 10 4")
        panes.pack(fill=tk.BOTH, expand=True)

        left_frame = ttk.LabelFrame(panes, text="Группы", padding=6)
        left_frame.pack(side=tk.LEFT, fill=tk.BOTH, expand=True, padx=(0, 6))

        self.group_listbox = tk.Listbox(
            left_frame,
            selectmode=tk.SINGLE,
            exportselection=False,
            font=theme.BODY_FONT,
            bg=theme.RECESS,
            fg=theme.TEXT,
            selectbackground=theme.ACCENT,
            selectforeground=theme.ACCENT_INK,
            relief=tk.FLAT,
            highlightthickness=1,
            highlightcolor=theme.ACCENT,
            highlightbackground=theme.BORDER,
        )
        group_scroll = ttk.Scrollbar(left_frame, orient=tk.VERTICAL, command=self.group_listbox.yview)
        self.group_listbox.configure(yscrollcommand=group_scroll.set)
        self.group_listbox.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        group_scroll.pack(side=tk.RIGHT, fill=tk.Y)
        self.group_listbox.bind("<<ListboxSelect>>", self._on_group_selected)

        right_frame = ttk.LabelFrame(panes, text="Состав выбранной группы", padding=6)
        right_frame.pack(side=tk.RIGHT, fill=tk.BOTH, expand=True, padx=(6, 0))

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
        members_scroll = ttk.Scrollbar(right_frame, orient=tk.VERTICAL, command=self.members_tree.yview)
        self.members_tree.configure(yscrollcommand=members_scroll.set)
        self.members_tree.pack(side=tk.LEFT, fill=tk.BOTH, expand=True)
        members_scroll.pack(side=tk.RIGHT, fill=tk.Y)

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
        name = simpledialog.askstring("Создать группу", "Название новой группы:", parent=self)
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
        new_name = simpledialog.askstring(
            "Переименовать группу",
            "Новое название группы:",
            initialvalue=group,
            parent=self,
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
