"""Shared dark palette and widget styles for DroidHub Desktop."""

from contextlib import suppress
from pathlib import Path
import sys
import tkinter as tk
from tkinter import font, ttk

from PIL import Image, ImageDraw, ImageTk

BACKGROUND = "#18191C"
SURFACE = "#222327"
SURFACE_HOVER = "#34363C"
RAISED = "#2B2D32"
RECESS = "#141518"
BORDER = "#41434B"
BORDER_SUBTLE = "#303238"
TEXT = "#F3F4F6"
MUTED = "#ACAFB8"
DIM = "#858891"
ACCENT = "#A3C5F7"
BORDER_FOCUS = ACCENT
ACCENT_HOVER = "#BBD5FA"
ACCENT_INK = "#17263D"
SELECTED = "#303F57"
SUCCESS = "#9BC9A9"
WARNING = "#E5BE89"
DANGER = "#EDA4A8"
INFO = ACCENT
CARD_BG = SURFACE
PHONE_BEZEL = "#3B3D44"

BODY_FONT = "TkDefaultFont"
SMALL_FONT = "DroidSmallFont"
BOLD_FONT = "DroidBoldFont"
TITLE_FONT = "DroidTitleFont"
BRAND_FONT = "DroidBrandFont"
MONO_FONT = "TkFixedFont"
BADGE_FONT = "DroidBadgeFont"


def _rounded_image(
    master: tk.Misc, fill: str, outline: str, radius: int, *,
    size: int | None = None, backdrop: str | None = None,
) -> ImageTk.PhotoImage:
    """Build the corners and edge pixels for a stretchable ttk element."""
    scale = 3
    size = (size or (radius * 2 + 3)) * scale
    image = Image.new("RGBA", (size, size))
    ImageDraw.Draw(image).rounded_rectangle(
        (0, 0, size - 1, size - 1), radius * scale, fill=fill, outline=outline, width=scale,
    )
    image = image.resize((size // scale, size // scale), Image.Resampling.LANCZOS)
    if backdrop is not None:
        background = Image.new("RGBA", image.size, backdrop)
        image = Image.alpha_composite(background, image).convert("RGB")
    return ImageTk.PhotoImage(image, master=master)


def _install_rounded_controls(root: tk.Tk, style: ttk.Style) -> None:
    standard = (RAISED, BORDER_SUBTLE)
    hover = (SURFACE_HOVER, BORDER)
    pressed = (SELECTED, BORDER)
    quiet = (BACKGROUND, BACKGROUND)
    disabled = (SURFACE, BORDER_SUBTLE)
    primary = (ACCENT, ACCENT)
    destructive = ("#38292E", "#594046")
    specs = {
        "TButton": (standard, hover, pressed, disabled),
        "Primary.TButton": (primary, (ACCENT_HOVER, ACCENT_HOVER), ("#8DAFE4", ACCENT), disabled),
        "Quiet.TButton": (quiet, standard, pressed, quiet),
        "Danger.TButton": (destructive, ("#493239", "#6B4851"), destructive, disabled),
        "Nav.TButton": (quiet, standard, pressed, quiet),
        "Current.Nav.TButton": (standard, hover, pressed, disabled),
        "TNotebook.Tab": (quiet, standard, standard, quiet),
    }
    surface_styles = ("TButton", "Compact.TButton", "Primary.TButton", "Quiet.TButton")
    for name in surface_styles:
        base = "TButton" if name == "Compact.TButton" else name
        specs[f"Surface.{name}"] = specs[base]
    images = {}
    radius = 9

    def skin(colors: tuple[str, str], backdrop: str = BACKGROUND) -> ImageTk.PhotoImage:
        key = (*colors, backdrop)
        if key not in images:
            images[key] = _rounded_image(root, *colors, radius, backdrop=backdrop)
        return images[key]

    for name, (normal, active, down, off) in specs.items():
        backdrop = SURFACE if name.startswith("Surface.") else BACKGROUND
        if backdrop == SURFACE:
            if name == "Surface.Quiet.TButton":
                normal = off = (SURFACE, SURFACE)
            style.configure(name, background=backdrop)
            style.map(name, background=[("disabled", backdrop)])
        element = f"DroidHub.{name}.background"
        focus = skin((normal[0], BORDER_FOCUS), backdrop)
        states = [("disabled", skin(off, backdrop)), ("focus", focus)]
        if name == "TNotebook.Tab":
            states = [("selected", "focus", skin((down[0], BORDER_FOCUS))), ("selected", skin(down))]
        style.element_create(
            element, "image", skin(normal, backdrop), *states,
            ("pressed", skin(down, backdrop)), ("active", skin(active, backdrop)),
            border=radius, padding=0, sticky="nsew",
        )
        padding = "Notebook.padding" if name == "TNotebook.Tab" else "Button.padding"
        label = "Notebook.label" if name == "TNotebook.Tab" else "Button.label"
        style.layout(name, [(element, {"sticky": "nsew", "children": [
            (padding, {"sticky": "nsew", "children": [(label, {"sticky": "nsew"})]}),
        ]})])
    style.element_create(
        "DroidHub.Search.field", "image", skin((RECESS, BORDER)),
        ("focus", skin((RECESS, BORDER_FOCUS))), border=radius, padding=0, sticky="nsew",
    )
    style.layout("Search.TEntry", [("DroidHub.Search.field", {"sticky": "nsew", "children": [
        ("Entry.padding", {"sticky": "nsew", "children": [("Entry.textarea", {"sticky": "nsew"})]}),
    ]})])
    root._droidhub_control_images = tuple(images.values())


def install(root: tk.Tk) -> None:
    """Install dark surfaces, typography and control states on a Tk root."""
    if hasattr(root, "_droidhub_control_images"):
        return
    families = set(font.families(root))
    default = font.nametofont(BODY_FONT, root)
    family = next(
        (name for name in ("SF Pro Text", "Helvetica Neue", "Segoe UI", "Inter") if name in families),
        default.actual("family"),
    )
    for name in (BODY_FONT, "TkTextFont", "TkMenuFont", "TkHeadingFont", "TkCaptionFont"):
        font.nametofont(name, root).configure(family=family, size=11)

    fixed = font.nametofont(MONO_FONT, root)
    mono_family = next(
        (name for name in ("SF Mono", "Menlo", "Cascadia Code", "Consolas") if name in families),
        fixed.actual("family"),
    )
    fixed.configure(family=mono_family, size=10)

    root._droidhub_fonts = []
    for name, size, weight in (
        (SMALL_FONT, 10, "normal"),
        (BOLD_FONT, 11, "bold"),
        (TITLE_FONT, 24, "bold"),
        (BRAND_FONT, 14, "bold"),
        (BADGE_FONT, 10, "bold"),
    ):
        ui_font = font.Font(root, name=name, family=family, size=size, weight=weight)
        root._droidhub_fonts.append(ui_font)

    root.configure(background=BACKGROUND)
    if root.tk.call("tk", "windowingsystem") == "aqua":
        def darken_window(window: tk.Misc) -> None:
            with suppress(tk.TclError):
                root.tk.call("::tk::unsupported::MacWindowStyle", "appearance", window._w, "darkaqua")

        def darken_dialog(event: tk.Event) -> None:
            if isinstance(event.widget, tk.Toplevel):
                darken_window(event.widget)

        darken_window(root)
        root.bind_all("<Map>", darken_dialog, add="+")
    for pattern, value in {
        "*Toplevel.background": BACKGROUND,
        "*Dialog.background": BACKGROUND,
        "*Canvas.background": BACKGROUND,
        "*Text.background": RECESS,
        "*Text.foreground": TEXT,
        "*Text.insertBackground": TEXT,
        "*Text.selectBackground": SELECTED,
        "*Text.selectForeground": TEXT,
        "*Menu.background": SURFACE,
        "*Menu.foreground": TEXT,
        "*Menu.activeBackground": SELECTED,
        "*Menu.activeForeground": TEXT,
        "*Listbox.background": RECESS,
        "*Listbox.foreground": TEXT,
        "*Listbox.selectBackground": SELECTED,
        "*Listbox.selectForeground": TEXT,
    }.items():
        root.option_add(pattern, value, "widgetDefault")

    style = ttk.Style(root)
    style.theme_use("clam")
    style.configure(".", background=BACKGROUND, foreground=TEXT, font=BODY_FONT,
                    bordercolor=BORDER_SUBTLE, lightcolor=BORDER_SUBTLE, darkcolor=BORDER_SUBTLE,
                    troughcolor=RECESS, focuscolor=BORDER_FOCUS)
    style.configure("Title.TLabel", font=TITLE_FONT)
    style.configure("Brand.TLabel", font=BRAND_FONT)
    style.configure("Header.TLabel", font=BOLD_FONT)
    style.configure("Status.TLabel", font=SMALL_FONT, foreground=MUTED)
    style.configure("Warning.TLabel", font=SMALL_FONT, foreground=WARNING)
    style.configure("Success.TLabel", font=SMALL_FONT, foreground=SUCCESS)
    style.configure("Danger.TLabel", font=SMALL_FONT, foreground=DANGER)
    style.configure("Badge.TLabel", font=BADGE_FONT, foreground=ACCENT, background=SELECTED, padding=(7, 2))
    style.configure("Surface.TFrame", background=SURFACE)
    style.configure("Surface.TLabel", background=SURFACE)
    style.configure("Title.Surface.TLabel", font=BRAND_FONT)
    style.configure("Status.Surface.TLabel", font=SMALL_FONT, foreground=MUTED)
    style.configure("TLabelframe", relief="solid", borderwidth=1, bordercolor=BORDER_SUBTLE)
    style.configure("TLabelframe.Label", font=BOLD_FONT, foreground=MUTED)

    style.configure("TButton", padding=(11, 7), borderwidth=0, width=0)
    style.map("TButton", background=[("disabled", BACKGROUND)], foreground=[("disabled", DIM)])
    style.configure("Primary.TButton", foreground=ACCENT_INK, font=BOLD_FONT, padding=(13, 8))
    style.configure("Quiet.TButton", foreground=MUTED, padding=(9, 6))
    style.map("Quiet.TButton", foreground=[("disabled", DIM), ("active", TEXT), ("focus", TEXT)])
    style.configure("Danger.TButton", foreground=DANGER)
    style.configure("Compact.TButton", padding=(8, 4), font=SMALL_FONT)
    style.configure("Nav.TButton", foreground=MUTED, padding=(14, 8), font=BOLD_FONT)
    style.map("Nav.TButton", foreground=[("active", TEXT), ("focus", TEXT)])
    style.configure("Current.Nav.TButton", foreground=TEXT)
    style.configure("Toolbar.TMenubutton", background=BACKGROUND, foreground=MUTED, arrowcolor=MUTED,
                    padding=(8, 6), borderwidth=0, relief="flat")
    style.map("Toolbar.TMenubutton", background=[("active", RAISED)],
              foreground=[("active", TEXT)], arrowcolor=[("active", TEXT)])

    for widget in ("TEntry", "TCombobox"):
        style.configure(widget, fieldbackground=RECESS, background=RAISED, padding=(9, 6),
                        insertcolor=TEXT, selectbackground=SELECTED, selectforeground=TEXT,
                        arrowcolor=MUTED, bordercolor=BORDER)
        style.map(widget, fieldbackground=[("readonly", RECESS), ("disabled", SURFACE)],
                  foreground=[("disabled", DIM)], bordercolor=[("focus", BORDER_FOCUS)])

    style.configure("TCheckbutton", indicatorbackground=RECESS, indicatorforeground=ACCENT,
                    upperbordercolor=BORDER, lowerbordercolor=BORDER, padding=(2, 2))
    style.map("TCheckbutton", indicatorbackground=[("selected", SELECTED), ("pressed", RAISED)],
              indicatorforeground=[("disabled", DIM)], background=[("active", BACKGROUND)])
    for name, background in (("Card.TCheckbutton", CARD_BG), ("Selected.Card.TCheckbutton", SELECTED)):
        style.configure(name, background=background, padding=1, indicatormargin=(0, 0, 3, 0))
        style.map(name, background=[("active", background)])

    style.configure("TNotebook", borderwidth=0, tabmargins=(0, 0, 0, 7),
                    lightcolor=BACKGROUND, darkcolor=BACKGROUND, bordercolor=BACKGROUND)
    style.configure("TNotebook.Tab", foreground=MUTED, padding=(14, 7), font=BOLD_FONT)
    style.map("TNotebook.Tab", foreground=[("selected", TEXT), ("active", TEXT)], padding=[])
    # The main notebook is controlled by the app toolbar. Nested notebooks retain their tabs.
    style.layout("Workspace.TNotebook.Tab", [])
    style.configure("Workspace.TNotebook", tabmargins=0, padding=0)

    style.configure("Treeview", background=RECESS, fieldbackground=RECESS,
                    rowheight=31, borderwidth=0, relief="flat", font=BODY_FONT)
    style.configure("Treeview.Heading", background=RAISED, foreground=MUTED,
                    font=BOLD_FONT, padding=(10, 7), relief="flat")
    style.map("Treeview", background=[("selected", SELECTED)], foreground=[("selected", TEXT)])
    style.map("Treeview.Heading", background=[("active", SURFACE_HOVER), ("pressed", RAISED)])

    style.configure("TSpinbox", fieldbackground=RECESS, background=RAISED, arrowcolor=MUTED,
                    insertcolor=TEXT, padding=(6, 4))

    style.configure("TProgressbar", background=ACCENT, troughcolor=RECESS)
    style.configure("Vertical.TScrollbar", background=BORDER, borderwidth=0,
                    lightcolor=BORDER, darkcolor=BORDER, arrowsize=0)
    style.map("Vertical.TScrollbar", background=[("active", MUTED)])
    _install_rounded_controls(root, style)


def draw_phone(canvas: tk.Canvas) -> None:
    """Draw a simple device symbol at the size of its canvas."""
    canvas.delete("all")
    size = int(canvas.cget("width"))
    unit = size / 36
    x0, y0, x1, y1 = (point * unit for point in (10, 5, 26, 31))
    r = 4 * unit
    canvas.create_polygon(
        x0, y0 + r, x0, y0, x0 + r, y0, x1 - r, y0, x1, y0, x1, y0 + r,
        x1, y1 - r, x1, y1, x1 - r, y1, x0 + r, y1, x0, y1, x0, y1 - r,
        smooth=True, splinesteps=16, fill="", outline=ACCENT, width=max(1.4, unit * 1.25),
    )
    canvas.create_line(16 * unit, 27 * unit, 20 * unit, 27 * unit,
                       fill=ACCENT, width=max(1.2, unit), capstyle=tk.ROUND)


def _brand_mark_path() -> Path | None:
    candidates = [Path(__file__).resolve().parent / "packaging" / "brand_mark.png"]
    meipass = getattr(sys, "_MEIPASS", None)
    if meipass:
        candidates.insert(0, Path(meipass) / "packaging" / "brand_mark.png")
    for path in candidates:
        if path.is_file():
            return path
    return None


def draw_mark(canvas: tk.Canvas) -> None:
    """Draw the DroidHub app mark in the header."""
    mark_path = _brand_mark_path()
    if mark_path is not None:
        with suppress(tk.TclError, OSError):
            size = int(canvas.cget("width"))
            mark = tk.PhotoImage(master=canvas, file=str(mark_path))
            canvas._droidhub_tile = mark
            canvas.create_image(size // 2, size // 2, image=mark, anchor="center")
            return
    draw_phone(canvas)
    tile = _rounded_image(canvas, SELECTED, BORDER, 8, size=int(canvas.cget("width")))
    canvas._droidhub_tile = tile
    background = canvas.create_image(0, 0, image=tile, anchor="nw")
    canvas.tag_lower(background)
