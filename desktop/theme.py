"""Shared dark palette and widget styles for DroidHub Desktop (Codex Dark aesthetic)."""

from contextlib import suppress
from pathlib import Path
import sys
import tkinter as tk
from tkinter import font, ttk

from PIL import Image, ImageDraw, ImageTk

# Strictly achromatic neutral graphite elevation ladder (R = G = B)
RECESS = "#141414"
BACKGROUND = "#181818"
SIDEBAR = "#1F1F1F"
NAVIGATION = SIDEBAR
SURFACE = "#242424"
CARD_BG = SURFACE
RAISED = "#2C2C2C"
SURFACE_HOVER = "#313131"
PILL_ACTIVE = SURFACE_HOVER
COMPOSER = "#343434"
PILL_RAISED = COMPOSER
PHONE_BEZEL = "#333333"

# Ultra-thin neutral borders
BORDER_SUBTLE = "#2B2B2B"
BORDER = "#3A3A3A"
BORDER_FOCUS = "#4B8BF4"

# Typography colors
TEXT = "#ECECEC"
MUTED = "#9A9A9A"
DIM = "#6E6E6E"

# Cobalt blue accent (strictly dosed)
ACCENT_FILL = "#1D5CC2"
ACCENT_HOVER = "#266AD6"
ACCENT_PRESSED = "#16499C"
ACCENT_INK = "#FFFFFF"
ACCENT = "#4B8BF4"
INFO = ACCENT
SELECTED = "#1D2C44"

# Soft semantic statuses
SUCCESS = "#5EC28A"
SUCCESS_BG = "#1B2D23"
WARNING = "#E29E5B"
WARNING_BG = "#31261B"
DANGER = "#E5737B"
DANGER_BG = "#331E20"

BODY_FONT = "TkDefaultFont"
SMALL_FONT = "DroidSmallFont"
BOLD_FONT = "DroidBoldFont"
HEADER_FONT = "DroidHeaderFont"
TITLE_FONT = "DroidTitleFont"
BRAND_FONT = "DroidBrandFont"
MONO_FONT = "TkFixedFont"
BADGE_FONT = "DroidBadgeFont"


def _rounded_image(
    master: tk.Misc, fill: str, outline: str, radius: int, *,
    size: int | None = None, backdrop: str | None = None,
) -> ImageTk.PhotoImage:
    """Build the corners and edge pixels for a stretchable 9-slice ttk element."""
    scale = 3
    px_size = (size or (radius * 2 + 4)) * scale
    image = Image.new("RGBA", (px_size, px_size))
    ImageDraw.Draw(image).rounded_rectangle(
        (0, 0, px_size - 1, px_size - 1), radius * scale, fill=fill, outline=outline, width=scale,
    )
    image = image.resize((px_size // scale, px_size // scale), Image.Resampling.LANCZOS)
    if backdrop is not None:
        background = Image.new("RGBA", image.size, backdrop)
        image = Image.alpha_composite(background, image).convert("RGB")
    return ImageTk.PhotoImage(image, master=master)


def make_checkbox_images(master: tk.Misc, backdrop: str = SURFACE) -> tuple[ImageTk.PhotoImage, ImageTk.PhotoImage, ImageTk.PhotoImage]:
    """Return (unchecked, checked, disabled) 16x16 rounded 4px Pillow checkbox images."""
    root = master._root()
    cache = getattr(root, "_droidhub_checkbox_cache", None)
    if cache is None:
        cache = {}
        root._droidhub_checkbox_cache = cache
    cached = cache.get(backdrop)
    if cached is not None:
        return cached

    scale = 3
    dim = 16
    px = dim * scale
    radius = 4 * scale

    def render(fill: str, outline: str, check_color: str | None = None) -> ImageTk.PhotoImage:
        img = Image.new("RGBA", (px, px))
        draw = ImageDraw.Draw(img)
        draw.rounded_rectangle((0, 0, px - 1, px - 1), radius, fill=fill, outline=outline, width=scale)
        if check_color:
            draw.line(
                [(4 * scale, 8.2 * scale), (6.8 * scale, 11 * scale), (12 * scale, 5 * scale)],
                fill=check_color, width=int(1.8 * scale), joint="curve",
            )
        img = img.resize((dim, dim), Image.Resampling.LANCZOS)
        bg = Image.new("RGBA", img.size, backdrop)
        return ImageTk.PhotoImage(Image.alpha_composite(bg, img).convert("RGB"), master=root)

    result = (
        render(BACKGROUND, "#4A4A4A"),
        render(ACCENT_FILL, ACCENT_FILL, "#FFFFFF"),
        render(SURFACE, BORDER, None),
    )
    cache[backdrop] = result
    return result


def draw_nav_icon(master: tk.Misc, name: str, color: str = MUTED, size: int = 16) -> ImageTk.PhotoImage:
    """Render a crisp 16x16 monochrome navigation icon using 3x supersampling."""
    scale = 3
    px = size * scale
    img = Image.new("RGBA", (px, px), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    w = max(2, int(1.4 * scale))

    if name == "park":
        for x0, y0 in ((2, 2), (9, 2), (2, 9), (9, 9)):
            d.rounded_rectangle(
                (x0 * scale, y0 * scale, (x0 + 5) * scale, (y0 + 5) * scale),
                1.2 * scale, outline=color, width=w,
            )
    elif name == "scripts":
        d.polygon(
            [(4.5 * scale, 2.5 * scale), (13 * scale, 8 * scale), (4.5 * scale, 13.5 * scale)],
            outline=color, width=w,
        )
    elif name == "network":
        d.ellipse((2 * scale, 2 * scale, 14 * scale, 14 * scale), outline=color, width=w)
        d.ellipse((5.5 * scale, 2 * scale, 10.5 * scale, 14 * scale), outline=color, width=max(2, int(1.1 * scale)))
        d.line([(2.5 * scale, 8 * scale), (13.5 * scale, 8 * scale)], fill=color, width=max(2, int(1.1 * scale)))
    elif name == "vault":
        d.rounded_rectangle((3 * scale, 7 * scale, 13 * scale, 14 * scale), 1.5 * scale, outline=color, width=w)
        d.arc((5 * scale, 2.5 * scale, 11 * scale, 9 * scale), start=180, end=360, fill=color, width=w)
        d.line([(5 * scale, 5.5 * scale), (5 * scale, 7 * scale)], fill=color, width=w)
        d.line([(11 * scale, 5.5 * scale), (11 * scale, 7 * scale)], fill=color, width=w)
    elif name == "phone":
        d.rounded_rectangle((4 * scale, 1.5 * scale, 12 * scale, 14.5 * scale), 2 * scale, outline=color, width=w)
        d.line([(6.8 * scale, 12.5 * scale), (9.2 * scale, 12.5 * scale)], fill=color, width=w)
    elif name == "usb":
        d.line([(8 * scale, 2 * scale), (8 * scale, 13 * scale)], fill=color, width=w)
        d.line([(8 * scale, 10 * scale), (4 * scale, 7 * scale), (4 * scale, 5 * scale)], fill=color, width=w)
        d.line([(8 * scale, 9 * scale), (12 * scale, 6 * scale), (12 * scale, 4.5 * scale)], fill=color, width=w)
        d.ellipse((6.5 * scale, 12 * scale, 9.5 * scale, 15 * scale), fill=color)
    elif name == "paths":
        d.rounded_rectangle((2 * scale, 3 * scale, 14 * scale, 13 * scale), 1.5 * scale, outline=color, width=w)
        d.line([(2 * scale, 6 * scale), (14 * scale, 6 * scale)], fill=color, width=w)
    elif name == "gateway":
        d.rounded_rectangle((2 * scale, 4 * scale, 14 * scale, 12 * scale), 2 * scale, outline=color, width=w)
        d.line([(5 * scale, 8 * scale), (11 * scale, 8 * scale)], fill=color, width=w)
        d.ellipse((4.5 * scale, 7 * scale, 6.5 * scale, 9 * scale), fill=color)
        d.ellipse((9.5 * scale, 7 * scale, 11.5 * scale, 9 * scale), fill=color)
    elif name == "help":
        d.ellipse((2 * scale, 2 * scale, 14 * scale, 14 * scale), outline=color, width=w)
        d.line([(8 * scale, 7.2 * scale), (8 * scale, 11.2 * scale)], fill=color, width=w)
        d.ellipse((7.2 * scale, 4.5 * scale, 8.8 * scale, 6.1 * scale), fill=color)
    elif name == "settings":
        import math
        d.ellipse((5.2 * scale, 5.2 * scale, 10.8 * scale, 10.8 * scale), outline=color, width=w)
        d.ellipse((3.2 * scale, 3.2 * scale, 12.8 * scale, 12.8 * scale), outline=color, width=max(2, int(1.1 * scale)))
        for deg in range(0, 360, 45):
            rad = math.radians(deg)
            x0 = 8 + math.cos(rad) * 4.8
            y0 = 8 + math.sin(rad) * 4.8
            x1 = 8 + math.cos(rad) * 6.4
            y1 = 8 + math.sin(rad) * 6.4
            d.line([(x0 * scale, y0 * scale), (x1 * scale, y1 * scale)], fill=color, width=w)
    else:
        for cx in (4, 8, 12):
            d.ellipse((cx * scale - scale, 7 * scale, cx * scale + scale, 9 * scale), fill=color)

    img = img.resize((size, size), Image.Resampling.LANCZOS)
    return ImageTk.PhotoImage(img, master=master)


def _install_rounded_controls(root: tk.Tk, style: ttk.Style) -> None:
    standard = (RAISED, BORDER)
    hover = (SURFACE_HOVER, "#484848")
    pressed = (COMPOSER, BORDER)
    disabled = (SURFACE, BORDER_SUBTLE)
    primary = (ACCENT_FILL, ACCENT_FILL)
    primary_hover = (ACCENT_HOVER, ACCENT_HOVER)
    primary_pressed = (ACCENT_PRESSED, ACCENT_PRESSED)
    destructive = (DANGER_BG, "#542D31")
    destructive_hover = ("#412326", "#6B383D")
    destructive_pressed = ("#2A1719", "#542D31")

    images: dict[tuple[str, str, str, int, int], ImageTk.PhotoImage] = {}

    def skin(
        colors: tuple[str, str],
        backdrop: str = BACKGROUND,
        radius: int = 8,
        *,
        size: int | None = None,
    ) -> ImageTk.PhotoImage:
        # ttk tiles the center of 9-slice images rather than stretching it.
        # Large tiles on Panel frames keep macOS Aqua fast, while controls keep
        # their natural minimum size.
        resolved = size or (radius * 2 + 4)
        key = (colors[0], colors[1], backdrop, radius, resolved)
        if key not in images:
            images[key] = _rounded_image(root, colors[0], colors[1], radius, size=resolved, backdrop=backdrop)
        return images[key]

    # Rounded panels with exact backdrop matching and large center tiles
    panel_specs = (
        ("Panel.TFrame", SURFACE, BORDER_SUBTLE, BACKGROUND, 12),
        ("Sidebar.Panel.TFrame", SURFACE, BORDER_SUBTLE, SIDEBAR, 12),
        ("Recess.Panel.TFrame", RECESS, BORDER_SUBTLE, SURFACE, 8),
        ("BgRecess.Panel.TFrame", RECESS, BORDER_SUBTLE, BACKGROUND, 10),
        ("FloatingBar.TFrame", SIDEBAR, BORDER_SUBTLE, BACKGROUND, 10),
        ("Alert.Success.TFrame", SUCCESS_BG, "#2D4F3B", SURFACE, 8),
        ("Alert.Warning.TFrame", WARNING_BG, "#4D3A26", SURFACE, 8),
        ("Alert.Danger.TFrame", DANGER_BG, "#542D31", SURFACE, 8),
        ("Card.TFrame", CARD_BG, BORDER_SUBTLE, BACKGROUND, 12),
        ("Hover.Card.TFrame", CARD_BG, BORDER, BACKGROUND, 12),
        ("Selected.Card.TFrame", "#292E38", "#4A5260", BACKGROUND, 12),
    )
    for pname, pfill, pborder, pback, pradius in panel_specs:
        el = f"DroidHub.{pname}.background"
        style.element_create(
            el, "image", skin((pfill, pborder), pback, radius=pradius, size=128),
            border=pradius, width=0, height=0, padding=0, sticky="nsew",
        )
        style.layout(pname, [(el, {"sticky": "nsew"})])
        style.configure(pname, background=pfill)

    # Button specs mapped by backdrop
    specs: dict[str, tuple[tuple[str, str], tuple[str, str], tuple[str, str], tuple[str, str], str, int]] = {
        # Default BACKGROUND (#181818)
        "TButton": (standard, hover, pressed, disabled, BACKGROUND, 8),
        "Compact.TButton": (standard, hover, pressed, disabled, BACKGROUND, 7),
        "Primary.TButton": (primary, primary_hover, primary_pressed, disabled, BACKGROUND, 8),
        "Quiet.TButton": ((BACKGROUND, BACKGROUND), (RAISED, BORDER_SUBTLE), pressed, (BACKGROUND, BACKGROUND), BACKGROUND, 8),
        "Danger.TButton": (destructive, destructive_hover, destructive_pressed, disabled, BACKGROUND, 8),
        "Nav.TButton": ((BACKGROUND, BACKGROUND), (RAISED, BORDER_SUBTLE), pressed, (BACKGROUND, BACKGROUND), BACKGROUND, 8),
        "Current.Nav.TButton": ((SURFACE_HOVER, SURFACE_HOVER), (COMPOSER, COMPOSER), pressed, disabled, BACKGROUND, 8),
        "Segmented.TButton": ((SURFACE, SURFACE), (RAISED, RAISED), (SURFACE_HOVER, SURFACE_HOVER), (SURFACE, SURFACE), SURFACE, 7),
        "Current.Segmented.TButton": ((SURFACE_HOVER, BORDER), (COMPOSER, BORDER), (SURFACE_HOVER, BORDER), (SURFACE, SURFACE), SURFACE, 7),
        "TNotebook.Tab": ((BACKGROUND, BACKGROUND), (RAISED, BORDER_SUBTLE), (SURFACE_HOVER, BORDER_SUBTLE), (BACKGROUND, BACKGROUND), BACKGROUND, 8),
        # Filter pills on BACKGROUND (#181818)
        "FilterPill.TButton": ((SURFACE, BORDER_SUBTLE), (RAISED, BORDER), (SURFACE_HOVER, BORDER), (SURFACE, BORDER_SUBTLE), BACKGROUND, 8),
        "Active.FilterPill.TButton": ((SURFACE_HOVER, BORDER), (COMPOSER, BORDER), (SURFACE_HOVER, BORDER), (SURFACE, BORDER_SUBTLE), BACKGROUND, 8),
        "Warning.FilterPill.TButton": ((WARNING_BG, "#4D3A26"), ("#3D2F20", "#614930"), (WARNING_BG, "#4D3A26"), (SURFACE, BORDER_SUBTLE), BACKGROUND, 8),
        # Sidebar (#1F1F1F)
        "Sidebar.Nav.TButton": ((SIDEBAR, SIDEBAR), ("#282828", "#282828"), (SURFACE_HOVER, SURFACE_HOVER), (SIDEBAR, SIDEBAR), SIDEBAR, 8),
        "Sidebar.Current.Nav.TButton": ((SURFACE_HOVER, SURFACE_HOVER), (COMPOSER, COMPOSER), (SURFACE_HOVER, SURFACE_HOVER), (SIDEBAR, SIDEBAR), SIDEBAR, 8),
        "Sidebar.Quiet.TButton": ((SIDEBAR, SIDEBAR), ("#282828", "#282828"), (SURFACE_HOVER, SURFACE_HOVER), (SIDEBAR, SIDEBAR), SIDEBAR, 8),
        # Surface (#242424)
        "Surface.TButton": (standard, hover, pressed, disabled, SURFACE, 8),
        "Surface.Compact.TButton": (standard, hover, pressed, disabled, SURFACE, 7),
        "Surface.Primary.TButton": (primary, primary_hover, primary_pressed, disabled, SURFACE, 8),
        "Surface.Quiet.TButton": ((SURFACE, SURFACE), (RAISED, BORDER_SUBTLE), pressed, (SURFACE, SURFACE), SURFACE, 8),
        "Surface.Danger.TButton": (destructive, destructive_hover, destructive_pressed, disabled, SURFACE, 8),
    }

    neutral_focus = "#525252"
    for name, (normal, active, down, off, backdrop, radius) in specs.items():
        if backdrop != BACKGROUND:
            style.configure(name, background=backdrop)
            style.map(name, background=[("disabled", backdrop)])
        element = f"DroidHub.{name}.background"
        states = [("disabled", skin(off, backdrop, radius=radius))]
        if name == "TNotebook.Tab":
            states = [
                ("selected", skin(down, backdrop, radius=radius)),
            ]
        style.element_create(
            element, "image", skin(normal, backdrop, radius=radius), *states,
            ("pressed", skin(down, backdrop, radius=radius)),
            ("active", skin(active, backdrop, radius=radius)),
            border=radius, padding=0, sticky="nsew",
        )
        padding = "Notebook.padding" if name == "TNotebook.Tab" else "Button.padding"
        label = "Notebook.label" if name == "TNotebook.Tab" else "Button.label"
        style.layout(name, [(element, {"sticky": "nsew", "children": [
            (padding, {"sticky": "nsew", "children": [(label, {"sticky": "nsew"})]}),
        ]})])

    # Custom transparent chevron arrow so Combobox right corners stay cleanly rounded
    chevron = Image.new("RGBA", (60, 33), (0, 0, 0, 0))
    ImageDraw.Draw(chevron).line([(20, 12), (30, 21), (40, 12)], fill=MUTED, width=4, joint="curve")
    combo_arrow = ImageTk.PhotoImage(chevron.resize((20, 11), Image.Resampling.LANCZOS), master=root)
    style.element_create("DroidHub.Combobox.downarrow", "image", combo_arrow, sticky="")

    # Rounded Entry & Search.TEntry for BACKGROUND and SURFACE (subtle neutral focus)
    for prefix, backdrop in (("", BACKGROUND), ("Surface.", SURFACE)):
        for entry_style in (f"{prefix}TEntry", f"{prefix}Search.TEntry"):
            field_el = f"DroidHub.{entry_style}.field"
            style.element_create(
                field_el, "image", skin((RECESS, BORDER), backdrop, radius=8),
                ("disabled", skin((SURFACE, BORDER_SUBTLE), backdrop, radius=8)),
                ("focus", skin((RECESS, neutral_focus), backdrop, radius=8)),
                border=8, padding=0, sticky="nsew",
            )
            style.layout(entry_style, [(field_el, {"sticky": "nsew", "children": [
                ("Entry.padding", {"sticky": "nsew", "children": [("Entry.textarea", {"sticky": "nsew"})]}),
            ]})])

        combo_style = f"{prefix}TCombobox"
        combo_el = f"DroidHub.{combo_style}.field"
        style.element_create(
            combo_el, "image", skin((RAISED, BORDER), backdrop, radius=8),
            ("disabled", skin((SURFACE, BORDER_SUBTLE), backdrop, radius=8)),
            ("focus", skin((RAISED, neutral_focus), backdrop, radius=8)),
            border=8, padding=0, sticky="nsew",
        )
        style.layout(combo_style, [(combo_el, {"sticky": "nswe", "children": [
            ("DroidHub.Combobox.downarrow", {"side": "right", "sticky": "ns"}),
            ("Combobox.padding", {"sticky": "nswe", "children": [("Combobox.textarea", {"sticky": "nswe"})]}),
        ]})])

    root._droidhub_control_images = (*images.values(), combo_arrow)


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
        (HEADER_FONT, 12, "bold"),
        (TITLE_FONT, 17, "bold"),
        (BRAND_FONT, 14, "bold"),
        (BADGE_FONT, 9, "bold"),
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
        "*Menu.activeBackground": SURFACE_HOVER,
        "*Menu.activeForeground": TEXT,
        "*Listbox.background": SURFACE,
        "*Listbox.foreground": TEXT,
        "*Listbox.selectBackground": SURFACE_HOVER,
        "*Listbox.selectForeground": TEXT,
        "*highlightColor": BORDER,
        "*highlightBackground": BORDER_SUBTLE,
    }.items():
        root.option_add(pattern, value, "widgetDefault")

    style = ttk.Style(root)
    style.theme_use("clam")
    style.configure(
        ".", background=BACKGROUND, foreground=TEXT, font=BODY_FONT,
        bordercolor=BORDER_SUBTLE, lightcolor=BORDER_SUBTLE, darkcolor=BORDER_SUBTLE,
        troughcolor=RECESS, focuscolor=BACKGROUND,
    )
    style.map(
        ".",
        bordercolor=[("focus", BORDER_SUBTLE)],
        lightcolor=[("focus", BORDER_SUBTLE)],
        darkcolor=[("focus", BORDER_SUBTLE)],
    )

    # Labels
    style.configure("Title.TLabel", font=TITLE_FONT, foreground=TEXT)
    style.configure("Brand.TLabel", font=BRAND_FONT, foreground=TEXT)
    style.configure("Header.TLabel", font=HEADER_FONT, foreground=TEXT)
    style.configure("Status.TLabel", font=SMALL_FONT, foreground=MUTED)
    style.configure("Dim.TLabel", font=SMALL_FONT, foreground=DIM)
    style.configure("Warning.TLabel", font=SMALL_FONT, foreground=WARNING)
    style.configure("Success.TLabel", font=SMALL_FONT, foreground=SUCCESS)
    style.configure("Danger.TLabel", font=SMALL_FONT, foreground=DANGER)
    style.configure("Badge.TLabel", font=BADGE_FONT, foreground=ACCENT, background=SELECTED, padding=(7, 2))
    style.configure("Success.Badge.TLabel", font=BADGE_FONT, foreground=SUCCESS, background=SUCCESS_BG, padding=(8, 2))
    style.configure("Warning.Badge.TLabel", font=BADGE_FONT, foreground=WARNING, background=WARNING_BG, padding=(8, 2))
    style.configure("Danger.Badge.TLabel", font=BADGE_FONT, foreground=DANGER, background=DANGER_BG, padding=(8, 2))

    # Surface / Sidebar variants
    style.configure("Surface.TFrame", background=SURFACE)
    style.configure("Surface.TLabel", background=SURFACE, foreground=TEXT)
    style.configure("Header.Surface.TLabel", background=SURFACE, foreground=TEXT, font=HEADER_FONT)
    style.configure("Title.Surface.TLabel", background=SURFACE, foreground=TEXT, font=BRAND_FONT)
    style.configure("Status.Surface.TLabel", background=SURFACE, foreground=MUTED, font=SMALL_FONT)
    style.configure("Dim.Surface.TLabel", background=SURFACE, foreground=DIM, font=SMALL_FONT)
    style.configure("Success.Surface.TLabel", background=SURFACE, foreground=SUCCESS, font=SMALL_FONT)
    style.configure("Warning.Surface.TLabel", background=SURFACE, foreground=WARNING, font=SMALL_FONT)
    style.configure("Danger.Surface.TLabel", background=SURFACE, foreground=DANGER, font=SMALL_FONT)
    style.configure("Sidebar.TFrame", background=SIDEBAR)
    style.configure("Sidebar.TLabel", background=SIDEBAR, foreground=TEXT)
    style.configure("Sidebar.Dim.TLabel", background=SIDEBAR, foreground=DIM, font=SMALL_FONT)
    style.configure("Sidebar.Status.TLabel", background=SIDEBAR, foreground=MUTED, font=SMALL_FONT)

    style.configure("TLabelframe", relief="solid", borderwidth=1, bordercolor=BORDER_SUBTLE, background=SURFACE)
    style.configure("TLabelframe.Label", font=BOLD_FONT, foreground=MUTED, background=SURFACE)

    # Buttons
    style.configure("TButton", padding=(12, 6), borderwidth=0, width=0, foreground=TEXT)
    style.map("TButton", background=[("disabled", BACKGROUND)], foreground=[("disabled", DIM)])
    style.configure("Compact.TButton", padding=(8, 4), font=SMALL_FONT, foreground=TEXT)
    style.configure("Primary.TButton", foreground=ACCENT_INK, font=BOLD_FONT, padding=(14, 7))
    style.map("Primary.TButton", foreground=[("disabled", DIM)])
    style.configure("Quiet.TButton", foreground=MUTED, padding=(10, 6))
    style.map("Quiet.TButton", foreground=[("disabled", DIM), ("active", TEXT), ("focus", TEXT)])
    style.configure("Danger.TButton", foreground=DANGER, padding=(12, 6))
    style.map("Danger.TButton", foreground=[("disabled", DIM)])

    for prefix in ("Surface.",):
        style.configure(f"{prefix}TButton", padding=(12, 6), borderwidth=0, width=0, foreground=TEXT, background=SURFACE)
        style.map(f"{prefix}TButton", foreground=[("disabled", DIM)])
        style.configure(f"{prefix}Compact.TButton", padding=(8, 4), font=SMALL_FONT, foreground=TEXT, background=SURFACE)
        style.map(f"{prefix}Compact.TButton", foreground=[("disabled", DIM)])
        style.configure(f"{prefix}Primary.TButton", foreground=ACCENT_INK, font=BOLD_FONT, padding=(14, 7), background=SURFACE)
        style.map(f"{prefix}Primary.TButton", foreground=[("disabled", DIM)])
        style.configure(f"{prefix}Quiet.TButton", foreground=MUTED, padding=(10, 6), background=SURFACE)
        style.map(f"{prefix}Quiet.TButton", foreground=[("disabled", DIM), ("active", TEXT), ("focus", TEXT)])
        style.configure(f"{prefix}Danger.TButton", foreground=DANGER, padding=(12, 6), background=SURFACE)
        style.map(f"{prefix}Danger.TButton", foreground=[("disabled", DIM)])

    style.configure("Nav.TButton", foreground=MUTED, padding=(12, 7), font=BOLD_FONT)
    style.map("Nav.TButton", foreground=[("active", TEXT), ("focus", TEXT)])
    style.configure("Current.Nav.TButton", foreground=TEXT, padding=(12, 7), font=BOLD_FONT)

    style.configure("Sidebar.Nav.TButton", foreground=MUTED, padding=(10, 7), font=BODY_FONT, anchor="w", background=SIDEBAR)
    style.map("Sidebar.Nav.TButton", foreground=[("active", TEXT), ("focus", TEXT)])
    style.configure("Sidebar.Current.Nav.TButton", foreground=TEXT, padding=(10, 7), font=BOLD_FONT, anchor="w", background=SIDEBAR)
    style.configure("Sidebar.Quiet.TButton", foreground=MUTED, padding=(10, 6), font=SMALL_FONT, anchor="w", background=SIDEBAR)
    style.map("Sidebar.Quiet.TButton", foreground=[("active", TEXT), ("focus", TEXT)])

    style.configure("Segmented.TButton", foreground=MUTED, padding=(12, 5), font=SMALL_FONT, background=SURFACE)
    style.map("Segmented.TButton", foreground=[("active", TEXT)])
    style.configure("Current.Segmented.TButton", foreground=TEXT, padding=(12, 5), font=BOLD_FONT, background=SURFACE)

    style.configure("FilterPill.TButton", foreground=MUTED, padding=(10, 4), font=SMALL_FONT)
    style.map("FilterPill.TButton", foreground=[("active", TEXT)])
    style.configure("Active.FilterPill.TButton", foreground=TEXT, padding=(10, 4), font=SMALL_FONT)
    style.configure("Warning.FilterPill.TButton", foreground=WARNING, padding=(10, 4), font=SMALL_FONT)

    style.configure(
        "Toolbar.TMenubutton", background=SIDEBAR, foreground=MUTED, arrowcolor=MUTED,
        padding=(6, 4), borderwidth=0, relief="flat",
    )
    style.map(
        "Toolbar.TMenubutton", background=[("active", RAISED)],
        foreground=[("active", TEXT)], arrowcolor=[("active", TEXT)],
    )

    # Inputs & Comboboxes
    for prefix, field_bg, bg_val in (("", RECESS, BACKGROUND), ("Surface.", RECESS, SURFACE)):
        for wname in (f"{prefix}TEntry", f"{prefix}Search.TEntry"):
            style.configure(
                wname, fieldbackground=field_bg, background=bg_val, padding=(10, 6),
                insertcolor=TEXT, selectbackground=SELECTED, selectforeground=TEXT,
                borderwidth=0,
            )
            style.map(wname, fieldbackground=[("readonly", field_bg), ("disabled", SURFACE)], foreground=[("disabled", DIM)])
        cname = f"{prefix}TCombobox"
        style.configure(
            cname, fieldbackground=RAISED, background=bg_val, padding=(10, 6),
            insertcolor=TEXT, selectbackground=SELECTED, selectforeground=TEXT,
            arrowcolor=MUTED, borderwidth=0,
        )
        style.map(
            cname,
            fieldbackground=[("readonly", RAISED), ("disabled", SURFACE)],
            foreground=[("disabled", DIM)],
        )

    # Checkbuttons (clean neutral dark, no harsh blue focus/fill)
    style.configure(
        "TCheckbutton", indicatorbackground=RECESS, indicatorforeground=TEXT,
        upperbordercolor=BORDER, lowerbordercolor=BORDER, padding=(2, 2), focuscolor=BACKGROUND,
    )
    style.map(
        "TCheckbutton",
        indicatorbackground=[("selected", "#454545"), ("pressed", RAISED)],
        indicatorforeground=[("disabled", DIM)],
        background=[("active", BACKGROUND)],
    )
    style.configure(
        "Surface.TCheckbutton", background=SURFACE, indicatorbackground=RECESS,
        indicatorforeground=TEXT, upperbordercolor=BORDER, lowerbordercolor=BORDER, padding=(2, 2), focuscolor=SURFACE,
    )
    style.map(
        "Surface.TCheckbutton",
        background=[("active", SURFACE)],
        indicatorbackground=[("selected", "#454545"), ("pressed", RAISED)],
    )
    for name, background in (("Card.TCheckbutton", CARD_BG), ("Selected.Card.TCheckbutton", SELECTED)):
        style.configure(name, background=background, padding=1, indicatormargin=(0, 0, 3, 0))
        style.map(name, background=[("active", background)])

    # Notebook
    style.configure(
        "TNotebook", borderwidth=0, tabmargins=(0, 0, 0, 7),
        lightcolor=BACKGROUND, darkcolor=BACKGROUND, bordercolor=BACKGROUND,
    )
    style.configure("TNotebook.Tab", foreground=MUTED, padding=(14, 7), font=BOLD_FONT)
    style.map("TNotebook.Tab", foreground=[("selected", TEXT), ("active", TEXT)], padding=[])
    style.layout("Workspace.TNotebook.Tab", [])
    style.configure("Workspace.TNotebook", tabmargins=0, padding=0, borderwidth=0)

    # Flat Treeview inside Surface — remove clam's Treeview.field to eliminate blue focus border
    style.layout(
        "Treeview",
        [("Treeview.padding", {"sticky": "nswe", "children": [
            ("Treeview.treearea", {"sticky": "nswe"}),
        ]})],
    )
    style.configure(
        "Treeview", background=SURFACE, fieldbackground=SURFACE, foreground=TEXT,
        rowheight=32, borderwidth=0, relief="flat", font=BODY_FONT,
        bordercolor=SURFACE, lightcolor=SURFACE, darkcolor=SURFACE, focuscolor=SURFACE,
    )
    style.configure(
        "Treeview.Heading", background=SURFACE, foreground=MUTED,
        font=SMALL_FONT, padding=(10, 7), relief="flat", borderwidth=0,
    )
    style.map(
        "Treeview",
        background=[("selected", SURFACE_HOVER)],
        foreground=[("selected", TEXT)],
        bordercolor=[("focus", SURFACE), ("active", SURFACE)],
        lightcolor=[("focus", SURFACE)],
        darkcolor=[("focus", SURFACE)],
    )
    style.map("Treeview.Heading", background=[("active", RAISED), ("pressed", SURFACE_HOVER)])

    style.configure(
        "TSpinbox", fieldbackground=RECESS, background=RAISED, arrowcolor=MUTED,
        insertcolor=TEXT, padding=(6, 4),
    )

    style.configure("TProgressbar", background=ACCENT_FILL, troughcolor=RECESS)
    style.configure(
        "Vertical.TScrollbar", background="#3E3E3E", troughcolor=BACKGROUND,
        borderwidth=0, lightcolor="#3E3E3E", darkcolor="#3E3E3E", arrowsize=0,
    )
    style.map("Vertical.TScrollbar", background=[("active", "#555555")])
    style.configure(
        "Horizontal.TScrollbar", background="#3E3E3E", troughcolor=SURFACE,
        borderwidth=0, lightcolor="#3E3E3E", darkcolor="#3E3E3E", arrowsize=0,
    )
    style.map("Horizontal.TScrollbar", background=[("active", "#555555")])

    style.layout(
        "Overlay.Vertical.TScrollbar",
        [("Vertical.Scrollbar.trough", {"sticky": "ns", "children": [
            ("Vertical.Scrollbar.thumb", {"expand": "1", "sticky": "nswe"}),
        ]})],
    )
    style.configure(
        "Overlay.Vertical.TScrollbar", background="#3E3E3E", troughcolor=SURFACE,
        borderwidth=0, relief="flat", width=6,
    )
    style.map("Overlay.Vertical.TScrollbar", background=[("active", "#555555"), ("pressed", "#666666")])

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
    canvas.create_line(
        16 * unit, 27 * unit, 20 * unit, 27 * unit,
        fill=ACCENT, width=max(1.2, unit), capstyle=tk.ROUND,
    )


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
    """Draw the DroidHub app mark in the sidebar header."""
    mark_path = _brand_mark_path()
    if mark_path is not None:
        with suppress(tk.TclError, OSError):
            size = int(canvas.cget("width"))
            pil_img = Image.open(mark_path).convert("RGBA").resize((size, size), Image.Resampling.LANCZOS)
            mark = ImageTk.PhotoImage(pil_img, master=canvas)
            canvas._droidhub_tile = mark
            canvas.create_image(size // 2, size // 2, image=mark, anchor="center")
            return
    draw_phone(canvas)
    tile = _rounded_image(canvas, SELECTED, BORDER, 7, size=int(canvas.cget("width")), backdrop=SIDEBAR)
    canvas._droidhub_tile = tile
    background = canvas.create_image(0, 0, image=tile, anchor="nw")
    canvas.tag_lower(background)
