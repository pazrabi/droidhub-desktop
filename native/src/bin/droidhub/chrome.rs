use super::Park;
use eframe::egui::{self, vec2, Align2, Color32 as C, FontId, Rect, RichText, Stroke};
// One native event loop per UI thread. Status formatters and custom painters
// share the palette selected for the current egui context.
pub(crate) struct Palette {
    pub(crate) canvas: C,
    pub(crate) inset: C,
    pub(crate) sidebar: C,
    pub(crate) surface: C,
    pub(crate) control: C,
    pub(crate) hover: C,
    pub(crate) line: C,
    pub(crate) selected: C,
    pub(crate) primary: C,
    pub(crate) accent: C,
    pub(crate) good: C,
    pub(crate) error: C,
    pub(crate) warning: C,
    pub(crate) muted: C,
    pub(crate) text: C,
}
const DARK: Palette = Palette {
    canvas: C::from_gray(16),
    inset: C::from_gray(12),
    sidebar: C::from_gray(20),
    surface: C::from_gray(26),
    control: C::from_gray(35),
    hover: C::from_gray(45),
    line: C::from_gray(44),
    selected: C::from_gray(50),
    primary: C::from_gray(240),
    accent: C::from_gray(244),
    good: C::from_gray(228),
    error: C::from_rgb(224, 108, 104),
    warning: C::from_gray(214),
    muted: C::from_gray(152),
    text: C::from_gray(238),
};
const LIGHT: Palette = Palette {
    canvas: C::from_gray(246),
    inset: C::from_gray(236),
    sidebar: C::from_gray(251),
    surface: C::from_gray(255),
    control: C::from_gray(248),
    hover: C::from_gray(238),
    line: C::from_gray(220),
    selected: C::from_gray(232),
    primary: C::from_gray(24),
    accent: C::from_gray(20),
    good: C::from_gray(32),
    error: C::from_rgb(178, 48, 44),
    warning: C::from_gray(44),
    muted: C::from_gray(106),
    text: C::from_gray(24),
};
thread_local! {
    static CURRENT: std::cell::Cell<&'static Palette> = const { std::cell::Cell::new(&DARK) };
}
pub(crate) fn colors() -> &'static Palette {
    CURRENT.get()
}

/// Page-level commands share the same height and spacing. Keep the primary
/// command first in the right-to-left group so its right edge stays fixed.
pub(crate) fn toolbar(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.set_min_height(32.);
        ui.spacing_mut().interact_size.y = 30.;
        ui.spacing_mut().item_spacing.x = 8.;
        ui.spacing_mut().button_padding = vec2(11., 5.);
        content(ui);
    });
}

pub(crate) fn trailing(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), content);
}

pub(crate) fn destructive(text: &str) -> egui::Button<'static> {
    destructive_if(true, text)
}

pub(crate) fn destructive_if(enabled: bool, text: &str) -> egui::Button<'static> {
    if enabled {
        egui::Button::new(RichText::new(text).color(colors().error))
            .fill(colors().error.gamma_multiply(0.08))
            .stroke(Stroke::new(1_f32, colors().error.gamma_multiply(0.45)))
            .corner_radius(6)
    } else {
        egui::Button::new(RichText::new(text).color(colors().muted))
            .fill(colors().control)
            .stroke(Stroke::new(1_f32, colors().line))
            .corner_radius(6)
    }
}

pub(crate) fn primary(text: impl Into<RichText>) -> egui::Button<'static> {
    primary_if(true, text)
}

pub(crate) fn primary_if(enabled: bool, text: impl Into<RichText>) -> egui::Button<'static> {
    if enabled {
        egui::Button::new(text.into().color(colors().canvas))
            .fill(colors().primary)
            .stroke(Stroke::NONE)
            .corner_radius(6)
    } else {
        egui::Button::new(text.into().color(colors().muted))
            .fill(colors().control)
            .stroke(Stroke::new(1_f32, colors().line))
            .corner_radius(6)
    }
}

pub(crate) fn segmented<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    current: &mut T,
    items: &[(T, &str, Option<&str>)],
) -> bool {
    let mut changed = false;
    let dark = ui.visuals().dark_mode;
    let active_fill = if dark {
        colors().control
    } else {
        colors().surface
    };
    let rtl = ui.layout().main_dir() == egui::Direction::RightToLeft;
    egui::Frame::new()
        .fill(colors().inset)
        .stroke(Stroke::new(1_f32, colors().line))
        .corner_radius(7)
        .inner_margin(egui::Margin::same(2))
        .show(ui, |ui| {
            let render = |ui: &mut egui::Ui| {
                ui.spacing_mut().item_spacing.x = 2.;
                ui.spacing_mut().interact_size.y = 26.;
                let mut draw_item = |&(value, label, hint): &(T, &str, Option<&str>)| {
                    let active = *current == value;
                    let text = if active {
                        RichText::new(label)
                            .font(bold(ui, 13.))
                            .color(colors().text)
                    } else {
                        RichText::new(label).size(13.).color(colors().muted)
                    };
                    let btn = egui::Button::new(text)
                        .fill(if active { active_fill } else { C::TRANSPARENT })
                        .stroke(Stroke::NONE)
                        .corner_radius(5)
                        .min_size(vec2(0., 26.));
                    let mut resp = ui.add(btn);
                    if let Some(hint) = hint {
                        resp = resp.on_hover_text(hint);
                    }
                    if resp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                        && !active
                    {
                        *current = value;
                        changed = true;
                    }
                };
                if rtl {
                    for item in items.iter().rev() {
                        draw_item(item);
                    }
                } else {
                    for item in items {
                        draw_item(item);
                    }
                }
            };
            if rtl {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), render);
            } else {
                ui.horizontal(render);
            }
        });
    changed
}

pub(crate) fn modal(id: impl Into<egui::Id>) -> egui::Modal {
    let dark = colors().canvas.r() < 128;
    let scrim = if dark {
        C::from_black_alpha(165)
    } else {
        C::from_black_alpha(80)
    };
    let frame = egui::Frame::new()
        .fill(colors().surface)
        .stroke(Stroke::new(1_f32, colors().line))
        .corner_radius(12)
        .inner_margin(18)
        .shadow(egui::epaint::Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: C::from_black_alpha(if dark { 140 } else { 36 }),
        });
    egui::Modal::new(id.into())
        .backdrop_color(scrim)
        .frame(frame)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusKind {
    Good,
    Running,
    Warning,
    Error,
    Muted,
}

pub(crate) fn status_pill(ui: &mut egui::Ui, text: &str, kind: StatusKind) -> egui::Response {
    let (mark, fg, bg, border) = match kind {
        StatusKind::Good => ("● ", colors().good, colors().control, colors().line),
        StatusKind::Running => ("● ", colors().text, colors().control, colors().line),
        StatusKind::Warning => ("◎ ", colors().warning, colors().control, colors().line),
        StatusKind::Error => (
            "× ",
            colors().error,
            colors().error.gamma_multiply(0.11),
            colors().error.gamma_multiply(0.45),
        ),
        StatusKind::Muted => ("○ ", colors().muted, colors().inset, colors().line),
    };
    let label = format!("{mark}{text}");
    let font = bold(ui, 11.5);
    let galley = ui.painter().layout_no_wrap(label, font, fg);
    let size = galley.size() + vec2(14., 6.);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, 5., bg);
        p.rect_stroke(
            rect,
            5.,
            Stroke::new(1_f32, border),
            egui::StrokeKind::Inside,
        );
        p.galley(rect.center() - galley.size() * 0.5, galley, fg);
    }
    resp
}

pub(crate) fn progress_bar(ui: &mut egui::Ui, fraction: f32, label: &str) {
    let frac = fraction.clamp(0.0, 1.0);
    let pct = format!("{}%", (frac * 100.0).round() as u32);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 5.;
        ui.horizontal(|ui| {
            ui.label(RichText::new(label).size(12.5).color(colors().muted));
            trailing(ui, |ui| {
                ui.label(
                    RichText::new(pct)
                        .font(FontId::monospace(12.))
                        .color(colors().text),
                );
            });
        });
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), 6.), egui::Sense::hover());
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            p.rect_filled(rect, 3., colors().inset);
            p.rect_stroke(
                rect,
                3.,
                Stroke::new(1_f32, colors().line),
                egui::StrokeKind::Inside,
            );
            let fill_w = (rect.width() * frac).max(if frac > 0.0 { 6. } else { 0. });
            if fill_w > 0.0 {
                let fill =
                    Rect::from_min_size(rect.min, vec2(fill_w.min(rect.width()), rect.height()));
                p.rect_filled(fill, 3., colors().primary);
            }
        }
    });
}

pub(crate) fn checkbox(ui: &mut egui::Ui, enabled: bool, checked: &mut bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        vec2(18., 20.),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    if enabled && resp.clicked() {
        *checked = !*checked;
    }
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let center = rect.center();
        let box_rect = Rect::from_center_size(center, vec2(15., 15.));
        if *checked {
            let fill = if enabled {
                colors().primary
            } else {
                colors().muted
            };
            p.rect_filled(box_rect, 4., fill);
            p.add(egui::Shape::line(
                vec![
                    center + vec2(-3.8, 0.2),
                    center + vec2(-1.0, 3.0),
                    center + vec2(4.0, -2.8),
                ],
                Stroke::new(1.7_f32, colors().canvas),
            ));
        } else {
            let border = if !enabled {
                colors().line.gamma_multiply(0.75)
            } else if resp.hovered() {
                colors().muted
            } else {
                colors().muted.gamma_multiply(0.55)
            };
            p.rect_filled(box_rect, 4., colors().inset);
            p.rect_stroke(
                box_rect,
                4.,
                Stroke::new(1.1_f32, border),
                egui::StrokeKind::Inside,
            );
        }
    }
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

pub(crate) fn pill(ui: &mut egui::Ui, text: &str, fg: C, bg: C, border: C) -> egui::Response {
    let font = bold(ui, 10.);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let size = galley.size() + vec2(8., 3.);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        p.rect_filled(rect, 4.5, bg);
        p.rect_stroke(
            rect,
            4.5,
            Stroke::new(1_f32, border),
            egui::StrokeKind::Inside,
        );
        p.galley(rect.center() - galley.size() * 0.5, galley, fg);
    }
    resp
}

pub(crate) fn labeled_checkbox(
    ui: &mut egui::Ui,
    enabled: bool,
    checked: &mut bool,
    label: impl Into<String>,
) -> bool {
    let text = label.into();
    let before = *checked;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 7.;
        checkbox(ui, enabled, checked);
        let color = if enabled {
            colors().text
        } else {
            colors().muted
        };
        let resp = ui.add(
            egui::Label::new(RichText::new(text).size(13.5).color(color))
                .sense(if enabled {
                    egui::Sense::click()
                } else {
                    egui::Sense::hover()
                })
                .selectable(false),
        );
        if enabled {
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                *checked = !*checked;
            }
        }
    });
    *checked != before
}

fn preference() -> std::path::PathBuf {
    droidhub_core::paths::storage_dir().join("appearance.txt")
}

fn save_mode(mode: &str) -> std::io::Result<()> {
    use std::io::Write;
    let path = preference();
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(mode.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

pub(super) fn initial_theme(ctx: &egui::Context) {
    install_titles(ctx);
    let mode = std::fs::read_to_string(preference()).unwrap_or_default();
    let system = mode.trim() == "system";
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("follow-system"), system));
    apply_theme(
        ctx,
        if system {
            ctx.system_theme() == Some(egui::Theme::Light)
        } else {
            mode.trim() == "light"
        },
    );
}
pub(super) fn sync_theme(ctx: &egui::Context) {
    if follows_system(ctx) {
        if let Some(theme) = ctx.system_theme() {
            if ctx.style().visuals.dark_mode != (theme == egui::Theme::Dark) {
                apply_theme(ctx, theme == egui::Theme::Light);
            }
        }
    }
}
fn follows_system(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::new("follow-system")))
        .unwrap_or_default()
}

// Use crisp native system faces (Regular, Medium, Bold, Mono), retaining egui fallbacks.
fn install_titles(ctx: &egui::Context) {
    let mut defs = egui::FontDefinitions::default();
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut loaded_any = false;

    #[cfg(target_os = "macos")]
    {
        if let Ok(mono) = std::fs::read("/System/Library/Fonts/SFNSMono.ttf") {
            defs.font_data
                .insert("dh-mono".into(), egui::FontData::from_owned(mono).into());
            defs.families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .insert(0, "dh-mono".into());
            loaded_any = true;
        }
        if let Ok(ttc) = std::fs::read("/System/Library/Fonts/HelveticaNeue.ttc") {
            let shared: std::sync::Arc<[u8]> = ttc.into();
            let mut regular = egui::FontData::from_owned(shared.to_vec());
            regular.index = 0;
            let mut medium = egui::FontData::from_owned(shared.to_vec());
            medium.index = 10;
            let mut bold_face = egui::FontData::from_owned(shared.to_vec());
            bold_face.index = 1;

            defs.font_data.insert("dh-body".into(), regular.into());
            defs.font_data.insert("dh-medium".into(), medium.into());
            defs.font_data.insert("dh-title".into(), bold_face.into());

            let prop = defs
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default();
            if defs.font_data.contains_key("dh-mono") {
                prop.insert(0, "dh-mono".into());
            }
            prop.insert(0, "dh-body".into());

            let mut med_chain = defs.families[&egui::FontFamily::Proportional].clone();
            med_chain.insert(0, "dh-medium".into());
            defs.families
                .insert(egui::FontFamily::Name("dh-medium".into()), med_chain);

            let mut bold_chain = defs.families[&egui::FontFamily::Proportional].clone();
            bold_chain.insert(0, "dh-title".into());
            defs.families
                .insert(egui::FontFamily::Name("dh-title".into()), bold_chain);
            loaded_any = true;
        }
    }

    if !loaded_any {
        #[cfg(target_os = "macos")]
        let paths = [
            "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
            "/System/Library/Fonts/Supplemental/Verdana Bold.ttf",
        ];
        #[cfg(windows)]
        let paths = [
            r"C:\Windows\Fonts\segoeuib.ttf",
            r"C:\Windows\Fonts\arialbd.ttf",
        ];
        #[cfg(not(any(windows, target_os = "macos")))]
        let paths = [
            "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        ];
        let Some(data) = paths.iter().find_map(|path| std::fs::read(path).ok()) else {
            return;
        };
        #[cfg(target_os = "macos")]
        let regular = "/System/Library/Fonts/Supplemental/Arial.ttf";
        #[cfg(windows)]
        let regular = r"C:\Windows\Fonts\segoeui.ttf";
        #[cfg(not(any(windows, target_os = "macos")))]
        let regular = "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf";
        if let Ok(data) = std::fs::read(regular) {
            defs.font_data
                .insert("dh-body".into(), egui::FontData::from_owned(data).into());
            defs.families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "dh-body".into());
        }
        let mut names = defs.families[&egui::FontFamily::Proportional].clone();
        defs.font_data
            .insert("dh-title".into(), egui::FontData::from_owned(data).into());
        names.insert(0, "dh-title".into());
        defs.families
            .insert(egui::FontFamily::Name("dh-title".into()), names);
    }

    ctx.set_fonts(defs);
}

pub(super) fn bold(ui: &egui::Ui, size: f32) -> FontId {
    if size < 16.5 {
        let med = egui::FontFamily::Name("dh-medium".into());
        if ui.fonts(|f| f.families().contains(&med)) {
            return FontId::new(size, med);
        }
    }
    let family = egui::FontFamily::Name("dh-title".into());
    if ui.fonts(|f| f.families().contains(&family)) {
        FontId::new(size, family)
    } else {
        FontId::proportional(size)
    }
}

#[cfg(test)]
pub(super) fn theme(ctx: &egui::Context) {
    install_titles(ctx);
    apply_theme(ctx, false);
}

pub(super) fn appearance(ui: &mut egui::Ui) {
    let mut mode = if follows_system(ui.ctx()) {
        "system"
    } else if ui.visuals().dark_mode {
        "dark"
    } else {
        "light"
    };
    if segmented(
        ui,
        &mut mode,
        &[
            ("system", "Как в системе", None),
            ("light", "Светлая", None),
            ("dark", "Тёмная", None),
        ],
    ) {
        ui.data_mut(|d| d.insert_temp(egui::Id::new("follow-system"), mode == "system"));
        let light = if mode == "system" {
            ui.ctx().system_theme() == Some(egui::Theme::Light)
        } else {
            mode == "light"
        };
        apply_theme(ui.ctx(), light);
        let failed = save_mode(mode).is_err();
        ui.data_mut(|d| d.insert_temp(egui::Id::new("appearance-write-error"), failed));
        ui.ctx().request_discard("appearance changed");
    }
}

fn apply_theme(ctx: &egui::Context, light: bool) {
    CURRENT.set(if light { &LIGHT } else { &DARK });
    ctx.set_theme(if light {
        egui::Theme::Light
    } else {
        egui::Theme::Dark
    });
    let mut v = if light {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    v.panel_fill = colors().canvas;
    v.window_fill = colors().surface;
    v.window_stroke = Stroke::new(1_f32, colors().line);
    v.window_corner_radius = 12.into();
    v.window_shadow = egui::epaint::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: C::from_black_alpha(if light { 28 } else { 115 }),
    };
    v.menu_corner_radius = 8.into();
    v.extreme_bg_color = colors().inset;
    v.faint_bg_color = colors().sidebar;
    v.code_bg_color = colors().inset;
    v.hyperlink_color = colors().accent;
    v.warn_fg_color = colors().warning;
    v.error_fg_color = colors().error;
    v.weak_text_color = Some(colors().muted);
    v.text_cursor.stroke = Stroke::new(1.8_f32, colors().text);
    v.selection.bg_fill = colors().selected;
    v.selection.stroke = Stroke::new(0_f32, colors().text);
    v.widgets.noninteractive.fg_stroke.color = colors().text;
    v.widgets.noninteractive.bg_stroke.color = colors().line;
    v.widgets.noninteractive.bg_fill = colors().surface;
    v.widgets.noninteractive.weak_bg_fill = colors().sidebar;
    for (w, fill, border) in [
        (&mut v.widgets.inactive, colors().control, colors().line),
        (&mut v.widgets.hovered, colors().hover, colors().line),
        (&mut v.widgets.active, colors().selected, colors().line),
        (&mut v.widgets.open, colors().selected, colors().line),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = Stroke::new(1_f32, border);
        w.fg_stroke.color = colors().text;
        w.corner_radius = 6.into();
        w.expansion = 0.;
    }
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = vec2(6., 6.);
        s.spacing.button_padding = vec2(10., 5.);
        s.spacing.interact_size.y = 28.;
        for (style, size) in [
            (egui::TextStyle::Body, 13.5),
            (egui::TextStyle::Button, 13.5),
            (egui::TextStyle::Heading, 19.),
            (egui::TextStyle::Small, 11.5),
        ] {
            s.text_styles.insert(style, FontId::proportional(size));
        }
    });
}

pub(super) fn tile_title(
    ui: &mut egui::Ui,
    name: &str,
    serial: &str,
    ready: bool,
    battery: Option<(u8, bool)>,
    charge_hint: impl FnOnce() -> String,
) -> egui::Response {
    let (rect, hit) = ui.allocate_exact_size(vec2(ui.available_width(), 20.), egui::Sense::click());
    let mut right = rect.right();
    let mut tooltip = format!("{name} · {serial}");
    if let Some((level, stale)) = battery {
        let color = match level {
            _ if stale => colors().muted,
            0..=15 => colors().error,
            16..=30 => colors().warning,
            _ => colors().muted,
        };
        let charge = ui.painter().text(
            rect.right_center(),
            Align2::RIGHT_CENTER,
            format!("{level}%"),
            FontId::monospace(11.5),
            color,
        );
        right = charge.left() - 6.;
        if hit.hovered() {
            tooltip.push_str(" · ");
            tooltip.push_str(&charge_hint());
        }
    }
    let text = RichText::new(name).font(bold(ui, 14.)).color(if ready {
        colors().text
    } else {
        colors().muted
    });
    let mut bounds = rect;
    bounds.set_right(right);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(bounds)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.set_clip_rect(bounds.intersect(ui.clip_rect()));
    child.add(egui::Label::new(text).truncate().selectable(false));
    hit.on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(super) fn tile_status(
    ui: &mut egui::Ui,
    local: bool,
    checked: &mut bool,
    state: &str,
    fallback: C,
    badges: impl FnOnce(&mut egui::Ui),
) -> (bool, egui::Response) {
    let (changed, mut area) = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            let before = *checked;
            checkbox(ui, local, checked);
            let changed = *checked != before;
            let mut area = ui.available_rect_before_wrap();
            area.set_height(20.);
            let remaining = ui
                .with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    badges(ui);
                    ui.available_width()
                })
                .inner;
            area.set_width(remaining);
            (changed, area)
        })
        .inner;
    let color = match state {
        "Ожидание" | "Нет связи" | "Пауза" => colors().muted,
        "Нет допуска" => colors().warning,
        "Видео" | "Снимок" | "Готов" if *checked => colors().accent,
        "Видео" | "Снимок" | "Готов" => colors().good,
        _ => fallback,
    };
    let font = FontId::proportional(11.5);
    let size = ui
        .painter()
        .layout_no_wrap(state.to_owned(), font.clone(), color)
        .size();
    if size.x + 15. > area.width() {
        area = ui
            .allocate_exact_size(vec2(ui.available_width(), 16.), egui::Sense::hover())
            .0;
    }
    let hit = ui.interact(area, ui.next_auto_id().with("status"), egui::Sense::click());
    let painter = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
    let end = area.right_center() - vec2(2., 0.);
    let dot_center = end - vec2(size.x + 8., 0.);
    if state == "Нет допуска" || state == "Переподключение" {
        painter.circle_stroke(dot_center, 2.8, Stroke::new(1.3_f32, color));
    } else {
        painter.circle_filled(dot_center, 2.8, color);
    }
    painter.text(end, Align2::RIGHT_CENTER, state, font, color);
    (changed, hit.on_hover_cursor(egui::CursorIcon::PointingHand))
}

pub(super) fn empty_grid(ui: &mut egui::Ui, empty: bool, height: f32) {
    let (heading, hint) = if empty {
        (
            "Телефонов пока нет",
            "Вставьте кабель USB и разблокируйте телефон.\nОн появится здесь автоматически.",
        )
    } else {
        ("Телефоны не найдены", "Измените поиск, статус или группу.")
    };
    ui.add_space((height * 0.40 - 80.).max(0.));
    ui.vertical_centered(|ui| {
        phone_icon(ui);
        ui.add_space(12.);
        ui.label(RichText::new(heading).font(bold(ui, 17.)));
        ui.add_space(5.);
        ui.label(RichText::new(hint).size(13.5).color(colors().muted));
    });
}
fn row(ui: &mut egui::Ui, id: usize, title: &str, active: bool, count: usize) -> bool {
    let font = if active {
        bold(ui, 14.)
    } else {
        FontId::proportional(14.)
    };
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), if id < 5 { 34. } else { 30. }),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, active, title)
    });
    let p = ui.painter();
    let color = if active {
        colors().accent
    } else if response.hovered() || response.has_focus() {
        colors().text
    } else {
        colors().muted
    };
    if active || response.hovered() || response.has_focus() {
        let fill = if active {
            colors().selected
        } else {
            colors().hover
        };
        p.rect_filled(rect, 7, fill);
    }
    let at = |x, y| rect.left_center() + vec2(10. + x, y - 8.);
    let stroke = Stroke::new(1.35_f32, color);
    let box_at = |x, y, w, h| {
        p.rect_stroke(
            Rect::from_min_size(at(x, y), vec2(w, h)),
            1.5,
            stroke,
            egui::StrokeKind::Middle,
        )
    };
    match id {
        0 => {
            for x in [2., 9.] {
                for y in [2., 9.] {
                    box_at(x, y, 5., 5.);
                }
            }
        }
        1 => {
            p.add(egui::Shape::closed_line(
                vec![at(4., 2.), at(13., 8.), at(4., 14.)],
                stroke,
            ));
        }
        2 => {
            p.circle_stroke(at(8., 8.), 6., stroke);
            p.add(egui::Shape::ellipse_stroke(
                at(8., 8.),
                vec2(2.5, 6.),
                stroke,
            ));
            p.line_segment([at(2., 8.), at(14., 8.)], stroke);
        }
        3 => {
            box_at(3., 7., 10., 7.);
            p.add(egui::Shape::line(
                (0..=12)
                    .map(|i| {
                        let a = i as f32 * std::f32::consts::PI / 12.;
                        at(8. + 3. * a.cos(), 7. - 4. * a.sin())
                    })
                    .collect(),
                stroke,
            ));
        }
        4 => {
            box_at(4., 1.5, 8., 13.);
            p.line_segment([at(7., 12.), at(9., 12.)], stroke);
        }
        5 => {
            p.circle_stroke(at(8., 8.), 2.5, stroke);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                let d = vec2(a.cos(), a.sin());
                p.line_segment([at(8., 8.) + 4.5 * d, at(8., 8.) + 6.8 * d], stroke);
            }
        }
        9 => {
            box_at(1.5, 5., 13., 9.);
            box_at(5., 2., 6., 3.);
            p.line_segment([at(2., 8.5), at(14., 8.5)], stroke);
            p.line_segment([at(8., 8.5), at(8., 10.5)], stroke);
        }
        _ => {
            p.circle_stroke(at(8., 8.), 6., stroke);
            p.text(
                at(8., 8.),
                Align2::CENTER_CENTER,
                "?",
                FontId::proportional(11.5),
                color,
            );
        }
    }
    p.text(
        rect.left_center() + vec2(34., 0.),
        Align2::LEFT_CENTER,
        title,
        font,
        color,
    );
    if count > 0 {
        let badge_color = if id == 4 {
            colors().accent
        } else {
            colors().muted
        };
        let digits = count.to_string().len() as f32;
        let badge_w = 14. + digits * 6.5;
        let pill_rect = Rect::from_center_size(
            rect.right_center() - vec2(badge_w * 0.5 + 8., 0.),
            vec2(badge_w, 18.),
        );
        p.rect_filled(
            pill_rect,
            9.,
            if active {
                colors().control
            } else {
                colors().inset
            },
        );
        p.text(
            pill_rect.center(),
            Align2::CENTER_CENTER,
            count.to_string(),
            FontId::proportional(11.5),
            badge_color,
        );
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}
#[cfg(test)]
fn adb_summary(rows: &[serde_json::Value], running: usize, queued: usize) -> String {
    let (mut usb, mut network) = (0, 0);
    for row in rows {
        if row["serial"]
            .as_str()
            .and_then(|s| s.rsplit_once(':'))
            .is_some_and(|(host, port)| {
                !host.is_empty() && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
            })
        {
            network += 1;
        } else if row["usb"].as_str().is_some_and(|s| !s.is_empty()) {
            usb += 1;
        }
    }
    let other = rows.len() - usb - network;
    let mut text = format!(
        "В списке ADB: {} (USB: {usb}, по сети: {network}",
        rows.len()
    );
    if other > 0 {
        text.push_str(&format!(", прочие: {other}"));
    }
    text.push_str(&format!(") | Окон scrcpy: {running}"));
    if queued > 0 {
        text.push_str(&format!(" | В очереди: {queued}"));
    }
    text
}
#[test]
fn adb_summary_counts_offline_and_network_before_usb() {
    use serde_json::json;
    assert_eq!(
        adb_summary(&[], 0, 0),
        "В списке ADB: 0 (USB: 0, по сети: 0) | Окон scrcpy: 0"
    );
    let rows = [
        json!({"serial":"A","usb":"1","status":"offline"}),
        json!({"serial":"host:5555","usb":"2"}),
        json!({"serial":"[::1]:5555"}),
        json!({"serial":"emulator-5554"}),
        json!({"serial":"foo:"}),
    ];
    assert_eq!(
        adb_summary(&rows, 2, 3),
        "В списке ADB: 5 (USB: 1, по сети: 2, прочие: 2) | Окон scrcpy: 2 | В очереди: 3"
    );
}

#[test]
fn navigation_screen_badge_uses_accent_color() {
    let ctx = egui::Context::default();
    theme(&ctx);
    let output = ctx.run(Default::default(), |ctx| {
        egui::SidePanel::left("test_nav").show(ctx, |ui| {
            row(ui, 0, "Парк", true, 3);
            row(ui, 4, "Экран телефона", false, 2);
        });
    });
    let mut found_park = None;
    let mut found_screen = None;
    for s in output.shapes {
        if let egui::Shape::Text(t) = s.shape {
            let text = t.galley.text();
            let color = t
                .galley
                .job
                .sections
                .first()
                .map(|sec| sec.format.color)
                .unwrap_or(t.fallback_color);
            if text == "3" {
                found_park = Some(color);
            } else if text == "2" {
                found_screen = Some(color);
            }
        }
    }
    assert_eq!(found_park, Some(colors().muted));
    assert_eq!(found_screen, Some(colors().accent));
}
pub(super) const PAGES: [&str; 13] = [
    "Телефоны",
    "Скрипты",
    "Сеть",
    "Хранилище",
    "Экраны",
    "Сервер DroidHub",
    "Диагностика",
    "Список устройств",
    "Привязки телефонов",
    "Инструменты",
    "Настройки",
    "Резервные копии",
    "Сервер и стенд",
];
pub(super) const PRIMARY: [usize; 3] = [0, 1, 2];
impl Park {
    pub(super) fn footer_summary(&self) -> String {
        if self.demo && self.page == 1 && self.scripts_tab == 0 {
            return "Демо · Пример на четырёх телефонах".into();
        }
        if self.snapshot.is_some() {
            return "Снимок · Только просмотр".into();
        }
        if self.error.is_some() {
            return "Не удалось проверить телефоны".into();
        }
        if self.updated.is_none() && !self.demo {
            return "Ищем телефоны…".into();
        }
        let ready = self.rows.iter().filter(|r| r["status"] == "ready").count();
        let demo = if self.demo { "Демо · " } else { "" };
        if self.rows.is_empty() {
            format!("{demo}Нет телефонов")
        } else {
            format!("{demo}На связи {ready} из {}", self.rows.len())
        }
    }
    pub(super) fn go_back(&mut self) {
        if self.page == 6 && self.setup.in_report() {
            self.setup.overview();
            return;
        }
        self.page = match self.page {
            3 | 6 | 7 | 11 | 12 => 9,
            5 | 8 => 12,
            9 | 10 => self.settings.preferences.last(),
            _ => 0,
        };
        self.card = None;
    }
    pub(super) fn navigation(&mut self, ctx: &egui::Context, pages: &[&str], _allowed: bool) {
        let free = self.wizard.is_none()
            && !self.settings.help
            && !self.settings.lab_open()
            && !self.passport
            && !ctx.wants_keyboard_input()
            && !egui::Popup::is_any_open(ctx)
            && ctx.memory(|m| m.top_modal_layer().is_none());
        if free
            && (self.page >= 4 || (self.page == 0 && self.card.is_some()))
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.go_back();
        }
        if free && self.settings.preferences.shortcuts() {
            if let Some(idx) = ctx.input_mut(|i| {
                [
                    (egui::Key::Num1, 0),
                    (egui::Key::Num2, 1),
                    (egui::Key::Num3, 4),
                    (egui::Key::Num4, 2),
                    (egui::Key::Num5, 9),
                    (egui::Key::Comma, 10),
                ]
                .into_iter()
                .find(|(k, _)| i.consume_key(egui::Modifiers::COMMAND, *k))
                .map(|(_, idx)| idx)
            }) {
                self.page = idx;
            }
        }
        let panel_resp = egui::SidePanel::left("navigation")
            .exact_width(180.)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(colors().sidebar)
                    .inner_margin(egui::Margin::symmetric(10, 14)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 4.;
                ui.horizontal(|ui| {
                    ui.add_space(4.);
                    let logo = self.brand.get_or_insert_with(|| {
                        let img =
                            image::load_from_memory(include_bytes!("../../../brand_mark.png"))
                                .expect("brand")
                                .to_rgba8();
                        ctx.load_texture(
                            "brand",
                            egui::ColorImage::from_rgba_unmultiplied(
                                [img.width() as usize, img.height() as usize],
                                &img,
                            ),
                            Default::default(),
                        )
                    });
                    ui.image((logo.id(), vec2(24., 24.)));
                    ui.label(RichText::new("DroidHub").font(bold(ui, 17.5)));
                });
                ui.add_space(12.);
                let screens_open = self.screens.running_count()
                    + self.wall.slot_count()
                    + self.opening.count()
                    + usize::from(self.viewer.as_ref().is_some_and(|v| v.running()));
                let pin_screens = screens_open > 0 || self.opening.has_slots() || self.page == 4;
                for id in [0usize, 1, 2] {
                    let count = if id == 0 {
                        self.rows.iter().filter(|r| r["status"] == "ready").count()
                    } else {
                        0
                    };
                    if row(ui, id, pages[id], self.page == id, count) {
                        self.page = id;
                    }
                }
                if pin_screens && row(ui, 4, pages[4], self.page == 4, screens_open) {
                    self.page = 4;
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 4.;
                    if row(ui, 6, "Справка", self.settings.help, 0) {
                        self.settings.help = true;
                    }
                    if row(ui, 5, "Настройки", self.page == 10, 0) {
                        self.page = 10;
                    }
                    if row(
                        ui,
                        9,
                        "Инструменты",
                        matches!(self.page, 3 | 5..=9 | 11 | 12),
                        0,
                    ) {
                        self.page = 9;
                    }
                    ui.separator();
                });
            });
        let r = panel_resp.response.rect;
        ctx.layer_painter(panel_resp.response.layer_id).vline(
            r.right() - 0.5,
            r.y_range(),
            Stroke::new(1_f32, colors().line),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn marking_a_phone_keeps_grid_stationary_and_editor_closed() {
        for width in [940., 1040.] {
            let ctx = egui::Context::default();
            theme(&ctx);
            let mut park = Park {
                demo: true,
                updated: Some(std::time::Instant::now()),
                organizer: Some(super::super::organizer::Organizer::new(None)),
                rows: vec![
                    serde_json::json!({"serial":"A","transport":"7","usb":"1","status":"ready","model":"Alpha"}),
                ],
                ..Default::default()
            };
            let render = |park: &mut Park, events: Vec<egui::Event>| {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 540.))),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        park.navigation(ctx, &PAGES, false);
                        egui::CentralPanel::default()
                            .frame(
                                egui::Frame::central_panel(&ctx.style())
                                    .inner_margin(egui::Margin::symmetric(18, 14)),
                            )
                            .show(ctx, |ui| park.content(ui, PAGES[0], false));
                    },
                );
                output
                    .shapes
                    .into_iter()
                    .filter_map(|s| match s.shape {
                        egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos)),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            render(&mut park, vec![]);
            let before = render(&mut park, vec![]);
            assert!(before.iter().any(|(t, _)| t == "Таблица"));
            assert!(!before
                .iter()
                .any(|(t, _)| t == "Выбрать скрипт…" || t == "Открыть экраны"));
            let name = before.iter().find(|(t, _)| t == "Alpha").unwrap().1;
            let status = before.iter().find(|(t, _)| t.trim() == "Готов").unwrap().1;
            assert!(!before.iter().any(|(t, _)| t.trim() == "USB"));
            assert!(status.x > name.x + 80.);
            let pos = egui::pos2(name.x + 9., status.y + 5.);
            for pressed in [true, false] {
                render(
                    &mut park,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        },
                    ],
                );
            }
            assert!(park.selected.contains_key("A"));
            assert!(park.card.is_none());
            let marked = render(&mut park, vec![]);
            for label in ["Выбрать скрипт…", "Открыть 1 экран", "Сеть…"]
            {
                assert!(marked.iter().any(|(t, _)| t == label), "{label}");
            }
            assert!(!marked.iter().any(|(t, _)| t == "Закрыть окна"));
            for pressed in [true, false] {
                let pos = name + vec2(4., 5.);
                render(
                    &mut park,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Default::default(),
                        },
                    ],
                );
            }
            assert!(park.card.is_some());
            for _ in 0..15 {
                render(&mut park, vec![]);
            }
            let after = render(&mut park, vec![]);
            let tile = |items: &[(String, egui::Pos2)]| {
                items
                    .iter()
                    .find(|(t, p)| t == "Alpha" && p.x < 500.)
                    .unwrap()
                    .1
            };
            assert_eq!(tile(&before), tile(&after));
            assert!(!after.iter().any(|(t, _)| t == "Сохранить"));
            for label in ["Проверить", "Сеть…", "Экспорт отчёта…"] {
                assert!(
                    after
                        .iter()
                        .any(|(t, p)| t == label && p.x > width - 260. && p.y < 535.),
                    "{label}"
                );
            }
            park.card = None;
            park.selected.clear();
            for _ in 0..15 {
                render(&mut park, vec![]);
            }
            let status = before.iter().find(|(t, _)| t == "Готов").unwrap().1 + vec2(4., 5.);
            let pointer = |pos, pressed| {
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    },
                ]
            };
            render(&mut park, pointer(status, true));
            park.rows[0]["transport"] = serde_json::json!("9");
            render(&mut park, vec![]);
            render(&mut park, pointer(status, false));
            assert!(park.card.is_none() && park.selected.is_empty());
            for down in [true, false] {
                render(&mut park, pointer(status, down));
            }
            assert!(park.card.take().is_some() && park.selected.is_empty());
            park.marks
                .measured("A", "9", 100, std::time::Instant::now(), false);
            let charged = render(&mut park, vec![]);
            let battery = charged.iter().find(|(t, _)| t == "100%").unwrap().1 + vec2(4., 5.);
            for down in [true, false] {
                render(&mut park, pointer(battery, down));
            }
            assert!(park.card.take().is_some() && park.selected.is_empty());
        }
    }
    fn draw(park: &mut Park, ctx: &egui::Context, escape: bool) {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(940., 540.))),
            ..Default::default()
        };
        if escape {
            input.events.push(egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            });
        }
        let _ = ctx.run(input, |ctx| {
            park.navigation(ctx, &PAGES, false);
            egui::CentralPanel::default().show(ctx, |ui| {
                assert!(ui.available_width() > 690.);
                park.content(ui, PAGES[park.page], false);
            });
        });
    }
    #[test]
    fn minimum_window_renders_empty_park_scripts_and_both_network_tabs() {
        let ctx = egui::Context::default();
        theme(&ctx);
        let mut park = Park {
            demo: true,
            updated: Some(std::time::Instant::now()),
            organizer: Some(super::super::organizer::Organizer::new(None)),
            ..Default::default()
        };
        for (page, tab) in [
            (0, 0),
            (1, 0),
            (1, 1),
            (1, 2),
            (2, 0),
            (2, 1),
            (3, 0),
            (4, 0),
            (7, 0),
            (8, 0),
        ] {
            park.page = page;
            park.scripts_tab = tab;
            park.network.cascades_tab = tab == 1;
            draw(&mut park, &ctx, false);
            assert_eq!(park.page, page);
            assert!(
                park.selected.is_empty() && park.viewer.is_none() && !park.screens.has_windows()
            );
        }
    }
    #[test]
    fn escape_returns_to_park_without_dismissing_an_open_dialog_first() {
        for (page, help, expected) in [
            (4, false, 0),
            (5, false, 12),
            (6, false, 9),
            (7, false, 9),
            (7, true, 7),
            (4, true, 4),
            (1, false, 1),
        ] {
            let mut park = Park {
                page,
                demo: true,
                updated: Some(std::time::Instant::now()),
                organizer: Some(super::super::organizer::Organizer::new(None)),
                ..Default::default()
            };
            park.settings.help = help;
            draw(&mut park, &egui::Context::default(), true);
            assert_eq!(park.page, expected);
        }
    }
}

pub(super) fn phone_icon(ui: &mut egui::Ui) {
    let (icon, _) = ui.allocate_exact_size(vec2(22., 34.), egui::Sense::hover());
    let blue = Stroke::new(1.7_f32, colors().accent);
    ui.painter()
        .rect_stroke(icon, 2., blue, egui::StrokeKind::Inside);
    ui.painter().hline(
        icon.center().x - 3. ..=icon.center().x + 3.,
        icon.bottom() - 5.,
        blue,
    );
}

pub(super) fn surface() -> egui::Frame {
    egui::Frame::new()
        .fill(colors().surface)
        .stroke(Stroke::new(1_f32, colors().line))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(16, 14))
}

#[test]
fn status_wraps_below_both_badges_without_clipping_or_widening_card() {
    let ctx = egui::Context::default();
    theme(&ctx);
    let _ = ctx.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.allocate_ui(vec2(148., 100.), |ui| {
                ui.set_width(148.);
                let mut checked = true;
                let mut badge = Rect::NOTHING;
                let (_, status) = tile_status(
                    ui,
                    true,
                    &mut checked,
                    "Переподключение",
                    colors().muted,
                    |ui| {
                        badge = ui.label("Hub").rect.union(ui.label("USB").rect);
                    },
                );
                assert!(
                    status.rect.top() >= badge.bottom(),
                    "{:?} vs {badge:?}",
                    status.rect
                );
                assert!(status.rect.width() <= 148.);
                assert!(checked);
                let (_, short) =
                    tile_status(ui, true, &mut checked, "Готов", colors().text, |ui| {
                        badge = ui.label("USB").rect;
                    });
                assert!(short.rect.right() <= badge.left());
                assert!(short.rect.y_range().contains(badge.center().y));
            })
        });
    });
}

#[derive(Default)]
struct AdbCounts {
    ready: usize,
    locked: usize,
    offline: usize,
    conflicts: usize,
    other: usize,
}

impl AdbCounts {
    fn from_rows(rows: &[serde_json::Value]) -> Self {
        let mut counts = Self::default();
        for row in rows {
            match row["status"].as_str() {
                Some("ready") => counts.ready += 1,
                Some("unauthorized") => counts.locked += 1,
                Some("offline") => counts.offline += 1,
                Some("conflict") => counts.conflicts += 1,
                _ => counts.other += 1,
            }
        }
        counts
    }
}

pub(super) fn registry_summary(ui: &mut egui::Ui, rows: &[serde_json::Value]) {
    let c = AdbCounts::from_rows(rows);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 12.;
        ui.weak("Сводка ADB")
            .on_hover_text("Все устройства ADB без учёта фильтров и групп");
        for (title, n, color) in [
            ("Готовы", c.ready, colors().text),
            ("Нет доступа", c.locked, colors().muted),
            ("Нет связи", c.offline, colors().muted),
            ("Конфликты", c.conflicts, colors().error),
            ("Другие", c.other, colors().accent),
        ] {
            if n > 0 {
                ui.separator();
                ui.label(RichText::new(format!("{title}  {n}")).color(color));
            }
        }
    });
}

pub(super) fn preview_hint(ui: &egui::Ui, rect: Rect, state: &str, missing: bool) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let (message, color) = match state {
        _ if missing => ("Нет связи", colors().muted),
        "ready" => ("Ждём изображение", colors().accent),
        "unauthorized" => (
            "Разблокируйте\nтелефон и разрешите\nотладку по USB",
            colors().warning,
        ),
        "conflict" => ("Проверьте USB\nи серийный номер", colors().error),
        "offline" => ("Проверьте\nподключение", colors().muted),
        "reconnecting" => ("Восстанавливаем\nсоединение", colors().accent),
        _ => ("Не готов", colors().muted),
    };
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    if rect.height() >= 90. {
        let notch =
            Rect::from_center_size(egui::pos2(rect.center().x, rect.top() + 9.), vec2(26., 3.));
        p.rect_filled(notch, 1.5, colors().line);
        let home = Rect::from_center_size(
            egui::pos2(rect.center().x, rect.bottom() - 8.),
            vec2(34., 2.5),
        );
        p.rect_filled(home, 1.5, colors().line);
    }
    let lines = message.lines().count() as f32;
    let center = rect.center() - vec2(0., lines * 7.5 + 10.);
    p.circle_filled(center, 20., color.gamma_multiply(0.11));
    p.circle_stroke(center, 20., Stroke::new(1_f32, color.gamma_multiply(0.32)));

    let stroke = Stroke::new(1.4_f32, color);
    if state == "unauthorized" && !missing {
        p.rect_stroke(
            Rect::from_center_size(center + vec2(0., 3.5), vec2(14., 10.)),
            2.5,
            stroke,
            egui::StrokeKind::Middle,
        );
        p.add(egui::Shape::line(
            (0..=16)
                .map(|i| {
                    let a = i as f32 * std::f32::consts::PI / 16.;
                    center + vec2(4.2 * a.cos(), -1.5 - 5.5 * a.sin())
                })
                .collect(),
            stroke,
        ));
        p.circle_filled(center + vec2(0., 3.5), 1.4, color);
    } else {
        p.rect_stroke(
            Rect::from_center_size(center, vec2(12., 19.)),
            2.5,
            stroke,
            egui::StrokeKind::Middle,
        );
        p.line_segment([center + vec2(-2., 6.5), center + vec2(2., 6.5)], stroke);
        if missing || state != "ready" {
            p.line_segment([center - vec2(9., 8.5), center + vec2(9., 8.5)], stroke);
        }
    }
    for (i, line) in message.lines().enumerate() {
        p.text(
            center + vec2(0., 34. + i as f32 * 16.),
            Align2::CENTER_CENTER,
            line,
            FontId::proportional(12.),
            colors().muted,
        );
    }
}

#[test]
fn overview_keeps_unknown_and_reconnecting_devices_in_total() {
    let rows = [
        "ready",
        "offline",
        "unauthorized",
        "conflict",
        "reconnecting",
        "unknown",
    ]
    .map(|status| serde_json::json!({"status":status}));
    let c = AdbCounts::from_rows(&rows);
    assert_eq!(
        (c.ready, c.offline, c.locked, c.conflicts, c.other),
        (1, 1, 1, 1, 2)
    );
}

#[test]
fn normal_text_has_contrast_in_both_themes() {
    fn luminance(c: C) -> f32 {
        let [r, g, b, _] = egui::Rgba::from(c).to_array();
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }
    for palette in [&DARK, &LIGHT] {
        for (fg, bg) in [
            (palette.canvas, palette.primary),
            (palette.muted, palette.surface),
            (palette.muted, palette.control),
            (palette.accent, palette.selected),
            (palette.good, palette.surface),
            (palette.warning, palette.selected),
        ] {
            let (a, b) = (luminance(fg), luminance(bg));
            let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            assert!(ratio >= 4.5, "{fg:?} on {bg:?}: {ratio}");
        }
        assert!(
            palette.warning.r().abs_diff(palette.muted.r()) >= 40,
            "warning must be visually distinct from muted"
        );
    }
    #[cfg(target_os = "macos")]
    {
        let ctx = egui::Context::default();
        install_titles(&ctx);
        let _ = ctx.run(Default::default(), |ctx| {
            let families = ctx.fonts(|f| f.families());
            assert!(families.contains(&egui::FontFamily::Name("dh-medium".into())));
            assert!(families.contains(&egui::FontFamily::Name("dh-title".into())));
        });
    }
}

#[test]
fn screens_tab_only_pins_in_sidebar_when_active_or_open() {
    let ctx = egui::Context::default();
    theme(&ctx);
    let nav_labels = |park: &mut Park| -> Vec<String> {
        let out = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900., 600.))),
                ..Default::default()
            },
            |ctx| {
                park.navigation(ctx, &PAGES, true);
            },
        );
        out.shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect()
    };
    let mut park = Park {
        page: 0,
        ..Default::default()
    };
    assert!(!nav_labels(&mut park).iter().any(|t| t == "Экраны"));

    park.opening.embed(vec![("SER1".into(), "1".into())]);
    assert!(nav_labels(&mut park).iter().any(|t| t == "Экраны"));

    park.opening.leave();
    park.page = 4;
    assert!(nav_labels(&mut park).iter().any(|t| t == "Экраны"));
}
