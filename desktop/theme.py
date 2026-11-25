"""Shared palette and widget styles for the desktop controller."""

import tkinter as tk
from tkinter import font, ttk

# --- Next-Gen Pro Studio Theme (Void Obsidian & Electric Neon Mint) ---
BACKGROUND = "#07080C"       # Deep void black workspace
SURFACE = "#0E1118"          # Elevated container and sidebar surface
SURFACE_HOVER = "#161B26"    # Interactive surface hover state
RAISED = "#181D2A"           # Raised cards, toolbars, and button surfaces
RECESS = "#030406"           # True OLED black for device screens and deep insets
BORDER = "#1E2536"           # Crisp 1px structural border lines
BORDER_SUBTLE = "#131722"    # Subtle divider lines
BORDER_FOCUS = "#00F5A0"     # Focus ring color (electric neon mint)
TEXT = "#FFFFFF"             # Crisp pure white text
MUTED = "#94A3B8"            # Clean secondary slate text
DIM = "#566378"              # Disabled / dim tertiary text
ACCENT = "#00F5A0"           # Hyper-vibrant Electric Neon Mint (Pro accent)
ACCENT_HOVER = "#33F7B3"     # Luminous neon mint hover state
ACCENT_INK = "#022416"       # High-contrast dark ink on accent background
SELECTED = "#0B261D"         # Deep emerald-tinted selection background
WARNING = "#FFB020"          # Vibrant amber for warnings / pending states
DANGER = "#FF455B"           # Electric coral red for close / error actions
INFO = "#00E5FF"             # Electric cyan for info chips and snapshots
CARD_BG = "#10141F"          # Smartphone card background
PHONE_BEZEL = "#171C28"      # Smartphone frame bezel

BODY_FONT = "TkDefaultFont"
SMALL_FONT = "DroidSmallFont"
BOLD_FONT = "DroidBoldFont"
TITLE_FONT = "DroidTitleFont"
BRAND_FONT = "DroidBrandFont"
MONO_FONT = "TkFixedFont"
BADGE_FONT = "DroidBadgeFont"


def install(root: tk.Tk) -> None:
    """Apply the futuristic pro dark theme to both ttk and classic Tk widgets."""
    families = set(font.families(root))
    default = font.nametofont(BODY_FONT, root)
    
    # Priority for clean modern typography
    family = next(
        (name for name in ("SF Pro Text", "SF Pro Display", "Inter", "Helvetica Neue", "Segoe UI") if name in families),
        default.actual("family"),
    )
    default.configure(family=family, size=11)
    
    mono_family = next(
        (name for name in ("SF Mono", "Menlo", "JetBrains Mono", "Cascadia Code", "Consolas") if name in families),
        "Menlo",
    )
    
    fixed = font.nametofont(MONO_FONT, root)
    fixed.configure(family=mono_family, size=10)

    named_fonts = set(font.names(root))
    root._droidhub_fonts = []
    for name, size, weight in (
        (SMALL_FONT, 10, "normal"),
        (BOLD_FONT, 11, "bold"),
        (TITLE_FONT, 18, "bold"),
        (BRAND_FONT, 15, "bold"),
        (BADGE_FONT, 9, "bold"),
    ):
        ui_font = font.Font(root, name=name, exists=name in named_fonts)
        ui_font.configure(family=family, size=size, weight=weight)
        root._droidhub_fonts.append(ui_font)

    root.configure(background=BACKGROUND)
    for pattern, value in {
        "*Toplevel.background": BACKGROUND,
        "*Dialog.background": BACKGROUND,
        "*Text.background": RECESS,
        "*Text.foreground": TEXT,
        "*Text.selectBackground": SELECTED,
        "*Text.selectForeground": TEXT,
        "*Menu.background": SURFACE,
        "*Menu.foreground": TEXT,
        "*Menu.activeBackground": SELECTED,
        "*Menu.activeForeground": ACCENT,
        "*Listbox.background": RECESS,
        "*Listbox.foreground": TEXT,
        "*Listbox.selectBackground": SELECTED,
        "*Listbox.selectForeground": ACCENT,
    }.items():
        root.option_add(pattern, value, "widgetDefault")

    style = ttk.Style(root)
    style.theme_use("clam")
    style.configure(".", background=BACKGROUND, foreground=TEXT, font=BODY_FONT,
                    bordercolor=BORDER, lightcolor=BORDER, darkcolor=BORDER,
                    troughcolor=RECESS, focuscolor=ACCENT)
    
    # Typography styles
    style.configure("Title.TLabel", font=TITLE_FONT, foreground=TEXT)
    style.configure("Brand.TLabel", font=BRAND_FONT, foreground=TEXT)
    style.configure("Header.TLabel", font=BOLD_FONT, foreground=TEXT)
    style.configure("Status.TLabel", font=SMALL_FONT, foreground=MUTED)
    style.configure("Warning.TLabel", font=SMALL_FONT, foreground=WARNING)
    style.configure("Success.TLabel", font=SMALL_FONT, foreground=ACCENT)
    style.configure("Danger.TLabel", font=SMALL_FONT, foreground=DANGER)
    style.configure("Badge.TLabel", font=BADGE_FONT, foreground=ACCENT, background=SELECTED, padding=(7, 2))
    
    style.configure("TLabelframe", relief="solid", borderwidth=1, bordercolor=BORDER)
    style.configure("TLabelframe.Label", font=BOLD_FONT, foreground=MUTED)

    # Standard secondary button (sleek dark slate with subtle border)
    style.configure("TButton", background=RAISED, foreground=TEXT, padding=(13, 8),
                    relief="flat", borderwidth=1, bordercolor=BORDER)
    style.map("TButton",
              background=[("disabled", SURFACE), ("pressed", SELECTED), ("active", SURFACE_HOVER)],
              foreground=[("disabled", DIM), ("pressed", ACCENT), ("active", TEXT)],
              bordercolor=[("focus", ACCENT), ("active", "#2D374D")])

    # Hero Primary action button (Electric Neon Mint)
    style.configure("Primary.TButton", background=ACCENT, foreground=ACCENT_INK,
                    font=BOLD_FONT, padding=(15, 9), relief="flat")
    style.map("Primary.TButton",
              background=[("disabled", SURFACE), ("pressed", ACCENT), ("active", ACCENT_HOVER)],
              foreground=[("disabled", DIM), ("active", ACCENT_INK)])

    # Ghost button (quiet toolbar button)
    style.configure("Quiet.TButton", background=SURFACE, foreground=MUTED, padding=(10, 6), relief="flat")
    style.map("Quiet.TButton",
              background=[("disabled", SURFACE), ("pressed", SELECTED), ("active", SURFACE_HOVER)],
              foreground=[("disabled", DIM), ("active", TEXT)])

    # Danger / Close button
    style.configure("Danger.TButton", background="#221115", foreground="#FF7A88",
                    padding=(11, 7), relief="flat", borderwidth=1, bordercolor="#4D1720")
    style.map("Danger.TButton",
              background=[("disabled", SURFACE), ("pressed", "#33151C"), ("active", "#2D1319")],
              foreground=[("disabled", DIM), ("active", "#FFA3AD")])

    # Compact button
    style.configure("Compact.TButton", padding=(8, 4), font=SMALL_FONT)

    # Modern Inset Input Fields
    for widget in ("TEntry", "TCombobox"):
        style.configure(widget, fieldbackground=RECESS, background=RAISED, padding=(10, 7),
                        insertcolor=TEXT, selectbackground=SELECTED, selectforeground=TEXT,
                        arrowcolor=MUTED, bordercolor=BORDER)
        style.map(widget, fieldbackground=[("readonly", RECESS), ("disabled", SURFACE)],
                  foreground=[("disabled", DIM)], bordercolor=[("focus", ACCENT)])

    # Custom Checkbuttons
    style.configure("TCheckbutton", indicatorbackground=RECESS, indicatorforeground=ACCENT,
                    upperbordercolor=BORDER, lowerbordercolor=BORDER, padding=(2, 2))
    style.map("TCheckbutton", indicatorbackground=[("selected", SELECTED), ("pressed", RAISED)],
              indicatorforeground=[("disabled", DIM)], background=[("active", BACKGROUND)])
    for name, background in (("Card.TCheckbutton", SURFACE), ("Selected.Card.TCheckbutton", SELECTED)):
        style.configure(name, background=background, padding=1, indicatormargin=(0, 0, 3, 0))
        style.map(name, background=[("active", background)])

    # Navigation Notebook & Segmented Tabs
    style.configure("TNotebook", borderwidth=0, tabmargins=(0, 4, 0, 0),
                    lightcolor=BACKGROUND, darkcolor=BACKGROUND, bordercolor=BACKGROUND)
    style.configure("TNotebook.Tab", background=BACKGROUND, foreground=MUTED,
                    padding=(18, 9), font=BOLD_FONT, borderwidth=1)
    tab_colors = [("selected", SELECTED), ("active", SURFACE), ("!selected", BACKGROUND)]
    tab_borders = [("selected", "#184232"), ("active", BORDER), ("!selected", BACKGROUND)]
    style.map("TNotebook.Tab", background=tab_colors, lightcolor=tab_borders,
              darkcolor=tab_borders, bordercolor=tab_borders, padding=[],
              foreground=[("selected", ACCENT), ("active", TEXT), ("!selected", MUTED)])

    # Professional Data Tables
    style.configure("Treeview", background=RECESS, fieldbackground=RECESS,
                    rowheight=36, borderwidth=1, relief="flat", font=BODY_FONT)
    style.configure("Treeview.Heading", background=RAISED, foreground=MUTED,
                    font=BOLD_FONT, padding=(11, 9), relief="flat")
    style.map("Treeview", background=[("selected", SELECTED)], foreground=[("selected", TEXT)])
    style.map("Treeview.Heading", background=[("active", SURFACE_HOVER), ("pressed", RAISED)])

    # Minimalist Sleek Scrollbar (Zero 90s arrows)
    style.configure("Vertical.TScrollbar", background=BORDER, borderwidth=0,
                    lightcolor=BORDER, darkcolor=BORDER, arrowsize=0, arrowcolor=MUTED)
    style.map("Vertical.TScrollbar", background=[("active", MUTED)])


def draw_mark(canvas: tk.Canvas) -> None:
    """Draw the high-tech modern DroidHub pro mark in a 36x36 canvas."""
    canvas.delete("all")
    # Outer squircle badge with subtle border
    canvas.create_rectangle(2, 2, 34, 34, fill=SURFACE, outline=BORDER, width=1)
    # Inner smartphone chassis
    canvas.create_rectangle(8, 6, 28, 30, fill=RECESS, outline=ACCENT, width=1.5)
    # Dynamic Island / Camera cutout
    canvas.create_oval(17, 8, 19, 10, fill=ACCENT, outline="")
    # Screen inner grid glow
    canvas.create_rectangle(11, 13, 25, 23, fill=SELECTED, outline="#134E3E", width=1)
    # Glowing hub pulse node
    canvas.create_oval(16, 16, 20, 20, fill=ACCENT, outline="")
    # Bottom home gesture pill
    canvas.create_line(15, 27, 21, 27, fill=ACCENT_HOVER, width=1.5)
