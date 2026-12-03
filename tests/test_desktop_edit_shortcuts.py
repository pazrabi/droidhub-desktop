import tkinter as tk
from tkinter import ttk

import pytest

from desktop.edit_shortcuts import install_edit_shortcuts


@pytest.mark.parametrize(("copy_key", "paste_key"), [("c", "v"), ("Cyrillic_es", "Cyrillic_em")])
def test_aqua_copy_paste_between_standard_widgets(copy_key, paste_key):
    try:
        root = tk.Tk()
    except tk.TclError as exc:
        pytest.skip(str(exc))
    try:
        if root.tk.call("tk", "windowingsystem") != "aqua":
            pytest.skip("macOS shortcuts")

        install_edit_shortcuts(root)
        # Keep the user's clipboard intact while exercising Tk's real key bindings.
        root.tk.call("rename", "clipboard", "::DroidHubTestClipboard")
        root.tk.call("proc", "clipboard", "action args",
                     "if {$action eq {append}} {set ::droidhub_copy [lindex $args end]}")
        root.tk.call("rename", "::tk::GetSelection", "::tk::DroidHubTestSelection")
        root.tk.call("proc", "::tk::GetSelection", "args", "return $::droidhub_copy")

        source = tk.Text(root, height=2)
        source.insert("1.0", "До Android 👋 после")
        source.configure(state="disabled")
        source.pack()
        root.update()
        source.focus_force()
        source.tag_add("sel", "1.3", "1.13")
        selected = source.get("sel.first", "sel.last")
        source.event_generate(f"<Command-{copy_key}>")
        assert root.getvar("droidhub_copy") == selected

        # Standard simpledialog uses tk.Entry; application forms also use ttk.Entry.
        for entry_type in (tk.Entry, ttk.Entry):
            entry = entry_type(root)
            entry.pack()
            entry.insert(0, "заменить")
            root.update()
            entry.focus_force()
            entry.selection_range(0, tk.END)
            entry.event_generate(f"<Command-{paste_key}>")
            assert entry.get() == selected
    finally:
        root.destroy()
