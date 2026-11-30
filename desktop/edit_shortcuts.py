"""Aqua editing shortcuts keyed by the physical key on alternate layouts."""

from __future__ import annotations

import tkinter as tk


_EDIT_ACTIONS = {"a": "SelectAll", "c": "Copy", "v": "Paste", "x": "Cut"}
_AQUA_EDIT_KEYS = {0: "a", 8: "c", 9: "v", 7: "x"}


def bind_edit_shortcuts(widget: tk.Widget) -> None:
    if widget.tk.call("tk", "windowingsystem") != "aqua":
        return

    def dispatch(event: tk.Event) -> str | None:
        key = event.keysym.lower()
        if not (key.isascii() and len(key) == 1):
            # Aqua stores the macOS virtual key in the high byte of %k.
            key = _AQUA_EDIT_KEYS.get((event.keycode >> 24) & 0xFF, "")
        action = _EDIT_ACTIONS.get(key)
        if action:
            widget.event_generate(f"<<{action}>>")
            return "break"
        return None

    widget.bind("<Command-KeyPress>", dispatch)
    widget.bind("<Control-KeyPress>", dispatch)
