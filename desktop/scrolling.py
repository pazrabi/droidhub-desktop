"""Overlay scrollbars and smooth wheel/trackpad scrolling."""

from __future__ import annotations

from contextlib import suppress
import tkinter as tk
from tkinter import ttk


def attach_scrollbar(widget: tk.Widget) -> ttk.Scrollbar:
    """Keep the scrollbar reachable whenever part of the content is hidden."""
    bar = ttk.Scrollbar(
        widget,
        orient=tk.VERTICAL,
        command=widget.yview,
        style="Overlay.Vertical.TScrollbar",
        takefocus=False,
    )
    visible_range = (0.0, 1.0)

    def show_if_needed(_event: tk.Event | None = None) -> None:
        if visible_range == (0.0, 1.0) or not widget.winfo_ismapped():
            bar.place_forget()
        elif not bar.place_info():
            bar.place(relx=1.0, x=-2, rely=0.0, y=2, relheight=1.0, height=-4, width=8, anchor="ne")
            bar.lift()

    def update(first: str, last: str) -> None:
        nonlocal visible_range
        visible_range = float(first), float(last)
        with suppress(tk.TclError):
            bar.set(*visible_range)
            show_if_needed()

    widget.configure(yscrollcommand=update)
    widget.bind("<Map>", show_if_needed, add="+")
    return bar


def touchpad_pixels(delta: int) -> int:
    """Decode Tk 9 Aqua's signed vertical delta from the low half of %D."""
    vertical = delta & 0xFFFF
    return 0x10000 - vertical if vertical & 0x8000 else -vertical


def enable_canvas_scroll(canvas: tk.Canvas) -> None:
    """Enable smooth wheel/trackpad and keyboard scrolling on a Canvas and its children."""
    root = canvas._root()
    canvas._droidhub_scrollable = True
    canvas.configure(takefocus=True, yscrollincrement=1)
    for key, amount in (("Up", -28), ("Down", 28)):
        canvas.bind(f"<{key}>", lambda _event, delta=amount: canvas.yview_scroll(delta, "units"))
    for key, direction in (("Prior", -1), ("Next", 1)):
        canvas.bind(f"<{key}>", lambda _event, delta=direction: canvas.yview_scroll(delta, "pages"))
    def _cancel_wheel(_event: tk.Event | None = None) -> None:
        timer = getattr(canvas, "_droidhub_wheel_timer", None)
        if timer is not None:
            with suppress(tk.TclError):
                canvas.after_cancel(timer)
            canvas._droidhub_wheel_timer = None
        canvas._droidhub_wheel_pending = 0

    canvas.bind("<Unmap>", _cancel_wheel, add="+")
    canvas.bind("<Destroy>", _cancel_wheel, add="+")

    if getattr(root, "_droidhub_canvas_wheel", False):
        return
    root._droidhub_canvas_wheel = True
    aqua = root.tk.call("tk", "windowingsystem") == "aqua"

    def _flush_wheel(target: tk.Canvas) -> None:
        target._droidhub_wheel_timer = None
        pixels = getattr(target, "_droidhub_wheel_pending", 0)
        target._droidhub_wheel_pending = 0
        if pixels:
            with suppress(tk.TclError):
                bbox = target.bbox("all")
                if bbox is not None:
                    content_h = bbox[3] - bbox[1]
                    view_h = target.winfo_height()
                    if content_h > view_h > 1:
                        target.configure(scrollregion=bbox)
                        target.yview_scroll(pixels, "units")

    def _resolve_widget(event: tk.Event) -> tk.Misc | None:
        widget = getattr(event, "widget", None)
        if isinstance(widget, str):
            with suppress(tk.TclError, KeyError):
                widget = root.nametowidget(widget)
        if not isinstance(widget, tk.Misc):
            with suppress(tk.TclError):
                widget = root.winfo_containing(event.x_root, event.y_root)
        return widget if isinstance(widget, tk.Misc) else None

    def wheel(event: tk.Event, *, precise: bool = False) -> str | None:
        if precise:
            pixels = touchpad_pixels(event.delta)
        elif event.num in (4, 5):
            pixels = -36 if event.num == 4 else 36
        else:
            pixels = -event.delta * 6 if aqua else round(-event.delta * 36 / 120)
        if not pixels:
            return None

        widget = _resolve_widget(event)
        while isinstance(widget, tk.Misc):
            if isinstance(widget, (ttk.Combobox, ttk.Spinbox, ttk.Scrollbar)):
                return None
            if isinstance(widget, (tk.Text, tk.Listbox, ttk.Treeview)):
                with suppress(tk.TclError):
                    if widget.yview() != (0.0, 1.0):
                        return None
            if getattr(widget, "_droidhub_scrollable", False):
                if aqua and (precise or event.delta):
                    widget._droidhub_wheel_pending = getattr(widget, "_droidhub_wheel_pending", 0) + pixels
                    if getattr(widget, "_droidhub_wheel_timer", None) is None:
                        with suppress(tk.TclError):
                            widget._droidhub_wheel_timer = widget.after(12, lambda w=widget: _flush_wheel(w))
                else:
                    with suppress(tk.TclError):
                        bbox = widget.bbox("all")
                        if bbox is not None and (bbox[3] - bbox[1]) > widget.winfo_height() > 1:
                            widget.configure(scrollregion=bbox)
                            widget.yview_scroll(pixels, "units")
                return "break"
            widget = widget.master
        return None

    for sequence in ("<MouseWheel>", "<Button-4>", "<Button-5>"):
        with suppress(tk.TclError):
            root.bind_all(sequence, wheel, add="+")
    if aqua:
        with suppress(tk.TclError):
            root.bind_all("<TouchpadScroll>", lambda event: wheel(event, precise=True), add="+")
