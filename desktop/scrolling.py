"""Transient overlay scrollbars and smooth wheel/trackpad scrolling."""

from __future__ import annotations

from contextlib import suppress
import tkinter as tk
from tkinter import ttk


def attach_scrollbar(widget: tk.Widget) -> ttk.Scrollbar:
    """Overlay a thin scrollbar during scroll movement without resizing content."""
    bar = ttk.Scrollbar(
        widget,
        orient=tk.VERTICAL,
        command=widget.yview,
        style="Overlay.Vertical.TScrollbar",
        takefocus=False,
    )
    first_visible = 0.0
    hide_timer: str | None = None

    def cancel() -> None:
        nonlocal hide_timer
        if hide_timer is not None:
            with suppress(tk.TclError):
                bar.after_cancel(hide_timer)
            hide_timer = None

    def hide(_event: tk.Event | None = None) -> None:
        cancel()
        with suppress(tk.TclError):
            bar.place_forget()

    def schedule_hide(_event: tk.Event | None = None) -> None:
        nonlocal hide_timer
        cancel()
        with suppress(tk.TclError):
            hide_timer = bar.after(900, hide)

    def update(first: str, last: str) -> None:
        nonlocal first_visible
        first_f, last_f = float(first), float(last)
        with suppress(tk.TclError):
            bar.set(first_f, last_f)
        moved = first_visible != first_f
        first_visible = first_f
        if first_f <= 0.0 and last_f >= 1.0:
            hide()
        elif moved and widget.winfo_ismapped():
            with suppress(tk.TclError):
                bar.place(relx=1.0, x=-2, rely=0.0, y=2, relheight=1.0, height=-4, width=6, anchor="ne")
                bar.lift()
                schedule_hide()

    widget.configure(yscrollcommand=update)
    widget.bind("<Unmap>", hide, add="+")
    bar.bind("<Destroy>", lambda _event: cancel(), add="+")
    bar.bind("<Enter>", lambda _event: cancel(), add="+")
    bar.bind("<Leave>", schedule_hide, add="+")
    return bar


def enable_canvas_scroll(canvas: tk.Canvas) -> None:
    """Enable smooth wheel/trackpad and keyboard scrolling on a Canvas and its children."""
    root = canvas._root()
    canvas._droidhub_scrollable = True
    canvas.configure(takefocus=True, yscrollincrement=1)
    for key, amount in (("Up", -28), ("Down", 28)):
        canvas.bind(f"<{key}>", lambda _event, delta=amount: canvas.yview_scroll(delta, "units"))
    for key, direction in (("Prior", -1), ("Next", 1)):
        canvas.bind(f"<{key}>", lambda _event, delta=direction: canvas.yview_scroll(delta, "pages"))
    if getattr(root, "_droidhub_canvas_wheel", False):
        return
    root._droidhub_canvas_wheel = True
    aqua = root.tk.call("tk", "windowingsystem") == "aqua"

    def wheel(event: tk.Event) -> str | None:
        widget = event.widget
        while isinstance(widget, tk.Misc):
            if isinstance(widget, (ttk.Combobox, ttk.Spinbox, ttk.Scrollbar)):
                return None
            if isinstance(widget, (tk.Text, tk.Listbox, ttk.Treeview)) and widget.yview() != (0.0, 1.0):
                return None
            if getattr(widget, "_droidhub_scrollable", False):
                if event.num in (4, 5):
                    pixels = -36 if event.num == 4 else 36
                elif event.delta:
                    pixels = -event.delta * 4 if aqua else round(-event.delta * 36 / 120)
                else:
                    return None
                with suppress(tk.TclError):
                    if widget.yview() != (0.0, 1.0):
                        widget.yview_scroll(pixels, "units")
                return "break"
            widget = widget.master
        return None

    for sequence in ("<MouseWheel>", "<Button-4>", "<Button-5>"):
        with suppress(tk.TclError):
            root.bind_all(sequence, wheel, add="+")
