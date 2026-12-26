//! Native controls, preview surface and responsive phone cards.
use super::{chrome, demo, viewer, Action, Key, Progress, Status, Task, View};
use eframe::egui::{
    self, pos2, vec2, Align2, Color32 as C, FontId, Pos2, Rect, Response, Sense, Stroke,
    StrokeKind, Ui,
};

#[derive(Clone, Copy)]
pub(crate) enum Icon {
    Eye,
    Usb,
    Clock,
    Play,
    More,
    Arrow,
    Stack,
    Live,
    Alert,
    Pause,
    Search,
    History,
    Plus,
    Back,
    Refresh,
    Check,
    Close,
    Hide,
    Filter,
    Grid,
}

impl Status {
    pub(crate) fn color(self, ui: &Ui) -> C {
        let dark = ui.visuals().dark_mode;
        match self {
            Self::Running | Self::Done => {
                if dark {
                    C::from_rgb(103, 214, 177)
                } else {
                    C::from_rgb(5, 117, 86)
                }
            }
            Self::Usb | Self::Attention => {
                if dark {
                    C::from_rgb(248, 186, 109)
                } else {
                    C::from_rgb(149, 76, 8)
                }
            }
            Self::Waiting => {
                if dark {
                    C::from_rgb(148, 185, 255)
                } else {
                    C::from_rgb(43, 88, 174)
                }
            }
            Self::Queued => {
                if dark {
                    C::from_rgb(183, 160, 241)
                } else {
                    C::from_rgb(104, 75, 160)
                }
            }
            _ => chrome::colors().muted,
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Running => Icon::Live,
            Self::Usb => Icon::Usb,
            Self::Attention => Icon::Alert,
            Self::Waiting | Self::Cancelling => Icon::Clock,
            Self::Queued => Icon::Stack,
            Self::PauseAfter | Self::Paused => Icon::Pause,
            Self::Done => Icon::Check,
            Self::Cancelled => Icon::Close,
            Self::Skipped => Icon::Arrow,
        }
    }
}

pub(crate) fn icon(ui: &Ui, at: Pos2, id: Icon, color: C) {
    let p = ui.painter();
    let line = Stroke::new(1.35_f32, color);
    let at_xy = |x, y| at + vec2(x, y);
    let draw = |points: &[(f32, f32)]| {
        p.add(egui::Shape::line(
            points.iter().map(|&(x, y)| at_xy(x, y)).collect(),
            line,
        ));
    };
    let circle = |x, y, r| {
        p.circle_stroke(at_xy(x, y), r, line);
    };
    match id {
        Icon::Eye | Icon::Hide => {
            p.add(egui::Shape::closed_line(
                (0..32)
                    .map(|i| {
                        let a = std::f32::consts::TAU * i as f32 / 32.;
                        at_xy(7.5 * a.cos(), 5. * a.sin() * a.sin().abs())
                    })
                    .collect(),
                line,
            ));
            circle(0., 0., 2.);
            if matches!(id, Icon::Hide) {
                draw(&[(-6., -6.), (6., 6.)]);
            }
        }
        Icon::Usb => {
            draw(&[
                (-4., -2.),
                (4., -2.),
                (4., 0.),
                (2., 3.),
                (-2., 3.),
                (-4., 0.),
                (-4., -2.),
            ]);
            for x in [-2., 2.] {
                draw(&[(x, -2.), (x, -6.)]);
            }
            draw(&[(0., 3.), (0., 5.), (2., 7.), (5., 7.)]);
        }
        Icon::Clock | Icon::History => {
            circle(0., 0., 6.1);
            draw(&[(0., -3.5), (0., 0.), (2.6, 1.8)]);
            if matches!(id, Icon::History) {
                draw(&[(-7., -6.), (-7., -2.), (-3., -2.)]);
            }
        }
        Icon::Play => draw(&[(-4., -5.), (5., 0.), (-4., 5.), (-4., -5.)]),
        Icon::More => {
            for x in [-5., 0., 5.] {
                p.circle_filled(at_xy(x, 0.), 1.35, color);
            }
        }
        Icon::Arrow => draw(&[(-2.5, -4.), (1.5, 0.), (-2.5, 4.)]),
        Icon::Back => {
            draw(&[(-6., 0.), (6., 0.)]);
            draw(&[(-1., -5.), (-6., 0.), (-1., 5.)]);
        }
        Icon::Stack => {
            draw(&[(-7., -3.), (0., -6.), (7., -3.), (0., 0.), (-7., -3.)]);
            for y in [0., 3.] {
                draw(&[(-7., y), (0., y + 3.), (7., y)]);
            }
        }
        Icon::Live => {
            for (x, h) in [(-6., 1.5), (-3., 4.), (0., 6.), (3., 3.5), (6., 1.5)] {
                draw(&[(x, -h), (x, h)]);
            }
        }
        Icon::Alert => {
            circle(0., 0., 6.4);
            draw(&[(0., -4.), (0., 1.)]);
            p.circle_filled(at_xy(0., 3.4), 0.9, color);
        }
        Icon::Pause => {
            for x in [-2., 2.] {
                draw(&[(x, -5.), (x, 5.)]);
            }
        }
        Icon::Search => {
            circle(-1.5, -1.5, 5.);
            draw(&[(2., 2.), (6.5, 6.5)]);
        }
        Icon::Plus => {
            draw(&[(-5.5, 0.), (5.5, 0.)]);
            draw(&[(0., -5.5), (0., 5.5)]);
        }
        Icon::Refresh => {
            p.add(egui::Shape::line(
                (0..=32)
                    .map(|i| {
                        let a = 3.55 + i as f32 * 0.17;
                        at_xy(6. * a.cos(), 6. * a.sin())
                    })
                    .collect(),
                line,
            ));
            draw(&[(-6., -6.), (-6., -2.), (-2., -2.)]);
        }
        Icon::Check => draw(&[(-5., 0.), (-1.6, 3.8), (5.5, -4.)]),
        Icon::Close => {
            draw(&[(-4., -4.), (4., 4.)]);
            draw(&[(4., -4.), (-4., 4.)]);
        }
        Icon::Grid => {
            for y in [-3.6, 3.6] {
                for x in [-3.6, 3.6] {
                    p.rect_stroke(
                        Rect::from_center_size(at_xy(x, y), vec2(5., 5.)),
                        1,
                        line,
                        StrokeKind::Inside,
                    );
                }
            }
        }
        Icon::Filter => {
            for (y, x) in [(-3., -2.), (3., 2.)] {
                draw(&[(-6., y), (x - 2., y)]);
                circle(x, y, 1.7);
                draw(&[(x + 2., y), (6., y)]);
            }
        }
    }
}

fn size(ui: &Ui, label: &str, font: FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(label.to_string(), font, chrome::colors().text)
        .size()
        .x
        .ceil()
}

/// A single line, truncated at glyph boundaries. The full value is available on hover.
pub(crate) fn line(ui: &Ui, rect: Rect, label: &str, font: FontId, color: C) {
    if !ui.is_rect_visible(rect) || rect.width() <= 0. {
        return;
    }
    let mut job =
        egui::text::LayoutJob::simple_singleline(label.replace(['\n', '\r'], " "), font, color);
    job.wrap.max_width = rect.width();
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    if galley.elided {
        ui.interact(
            rect,
            ui.id()
                .with(("full", label, rect.left().to_bits(), rect.top().to_bits())),
            Sense::hover(),
        )
        .on_hover_text(label);
    }
    ui.painter().galley(
        rect.left_center() - vec2(0., galley.size().y * 0.5),
        galley,
        color,
    );
}

fn hit(ui: &Ui, rect: Rect, id: impl std::hash::Hash, name: &str) -> Response {
    let r = ui
        .interact(rect, ui.id().with(id), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, r.enabled(), name));
    if r.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.),
            7,
            Stroke::new(1_f32, Status::Waiting.color(ui)),
            StrokeKind::Outside,
        );
    }
    r
}

pub(crate) fn tool(
    ui: &mut Ui,
    ic: Icon,
    label: &str,
    hint: &str,
    selected: bool,
    primary: bool,
) -> Response {
    let colors = chrome::colors();
    let font = if primary {
        chrome::bold(ui, 13.)
    } else {
        FontId::proportional(13.)
    };
    let w = if label.is_empty() {
        31.
    } else {
        size(ui, label, font.clone()) + 43.
    };
    let (_, rect) = ui.allocate_space(vec2(w, 32.));
    let r = hit(
        ui,
        rect,
        ("tool", hint),
        if label.is_empty() { hint } else { label },
    );
    let hot = r.hovered() || r.has_focus();
    let (fg, bg) = if primary {
        (colors.canvas, colors.primary)
    } else if selected {
        (colors.text, colors.selected)
    } else if hot {
        (colors.text, colors.hover)
    } else {
        (colors.muted, C::TRANSPARENT)
    };
    ui.painter().rect_filled(rect, 7, bg);
    icon(
        ui,
        pos2(
            rect.left() + if label.is_empty() { w / 2. } else { 18. },
            rect.center().y,
        ),
        ic,
        fg,
    );
    if !label.is_empty() {
        ui.painter().text(
            rect.left_center() + vec2(32., 0.),
            Align2::LEFT_CENTER,
            label,
            font,
            fg,
        );
    }
    r.on_hover_text(hint)
}

pub(crate) struct Frames<'a> {
    pub sources: &'a viewer::Thumbnails,
    pub candidates: viewer::Candidates,
    pub rows: &'a [serde_json::Value],
    pub enabled: bool,
    pub demo: bool,
}

impl Frames<'_> {
    fn phone(&mut self, ui: &Ui, slot: Rect, task: &Task, large: bool) -> Option<&'static str> {
        if !ui.is_rect_visible(slot) {
            return None;
        }
        let serial = &task.target.serial;
        let transport = (!self.demo && self.enabled)
            .then(|| super::transport(self.rows, serial))
            .flatten();
        if let Some(tid) = transport {
            if large {
                self.candidates.inspect(serial, tid);
            } else {
                self.candidates.add(serial, tid, false, true);
            }
        }
        let (frame, failure) = match transport.and_then(|tid| self.sources.tile(serial, tid)) {
            Some(viewer::Tile::Frame(texture, _)) => (Some(texture), None),
            Some(viewer::Tile::Failed(reason)) => (None, Some(viewer::message(reason))),
            _ => (None, None),
        };
        let p = ui.painter();
        let aspect = frame
            .map(|texture| {
                let s = texture.size_vec2();
                s.x / s.y.max(1.)
            })
            .unwrap_or(0.47);
        let max = slot.shrink(4.).size();
        let height = max.y.min(max.x / aspect);
        let inner = Rect::from_center_size(slot.center(), vec2(height * aspect, height));
        let shell = inner.expand(4.);
        let radius = (inner.width().min(inner.height()) * 0.16).clamp(7., 25.);
        p.rect_filled(
            shell.translate(vec2(0., 2.)),
            radius + 3.,
            C::from_black_alpha(43),
        );
        p.rect_filled(shell, radius + 3., C::from_gray(9));
        p.rect_stroke(
            shell,
            radius + 3.,
            Stroke::new(1.2_f32, C::from_gray(89)),
            StrokeKind::Inside,
        );
        if let Some(texture) = frame {
            egui::Image::new(texture)
                .corner_radius(radius)
                .paint_at(ui, inner);
        } else if let Key::Demo(index) = task.target.key {
            demo::screen(ui, inner, index, task.status, radius);
        } else {
            // No fabricated screens or stale frames when a session becomes unavailable.
            // The journal can still say "running" while a cable is unplugged.
            // Keep the worker's state, but show the actual screen availability here.
            let offline = self.enabled && transport.is_none();
            let accent = if offline || failure.is_some() {
                Status::Usb.color(ui)
            } else {
                task.status.color(ui)
            };
            let tint = accent.gamma_multiply(if ui.visuals().dark_mode { 0.11 } else { 0.07 });
            p.rect_filled(inner, radius, chrome::colors().inset);
            p.rect_filled(inner, radius, tint);
            let at = inner.center() - vec2(0., 9.);
            p.circle_filled(at, 15., accent.gamma_multiply(0.09));
            let (ic, label) = if offline {
                (Icon::Usb, "Нет USB")
            } else if failure.is_some() {
                (Icon::Alert, "Нет кадра")
            } else if transport.is_some() {
                (Icon::Eye, "Ждём кадр")
            } else {
                match task.status {
                    Status::Usb => (Icon::Usb, "Нет USB"),
                    Status::Paused => (Icon::Pause, "Пауза"),
                    _ => (task.status.icon(), task.kind.badge()),
                }
            };
            icon(ui, at, ic, accent);
            let font = FontId::proportional(if large {
                13.
            } else if inner.width() < 74. {
                9.5
            } else {
                10.5
            });
            // Some compact mode labels are wider than the phone bezel.
            if size(ui, label, font.clone()) <= inner.width() - 3. {
                p.text(
                    at + vec2(0., 25.),
                    Align2::CENTER_CENTER,
                    label,
                    font,
                    chrome::colors().text,
                );
            }
            p.circle_filled(inner.center_top() + vec2(0., 6.), 1.8, C::from_gray(12));
            p.rect_filled(
                Rect::from_center_size(
                    inner.center_bottom() - vec2(0., 5.),
                    vec2(inner.width() * 0.3, 1.6),
                ),
                2,
                chrome::colors().muted,
            );
        }
        failure
    }
}

fn slot(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y - h / 2.), vec2(w.max(0.), h))
}

pub(super) fn progress(ui: &Ui, rect: Rect, task: &Task) {
    let font = FontId::proportional(12.);
    let colors = chrome::colors();
    let Progress::Count(done, total, unit) = task.progress else {
        if let Progress::Text(text) = &task.progress {
            icon(
                ui,
                rect.left_center() + vec2(7., 0.),
                Icon::Clock,
                colors.muted,
            );
            line(
                ui,
                slot(rect.left() + 20., rect.center().y, rect.width() - 20., 18.),
                text,
                font,
                colors.muted,
            );
        }
        return;
    };
    let label = format!("{done} из {total} {unit}");
    let w = size(ui, &label, font.clone()).min(rect.width());
    let label_rect = slot(rect.right() - w, rect.center().y, w, 18.);
    line(ui, label_rect, &label, font, colors.text);
    let remaining = rect.width() - w - 10.;
    if remaining < 20. || total == 0 {
        return;
    }
    let accent = task.status.color(ui);
    let dim = if ui.visuals().dark_mode {
        C::from_gray(60)
    } else {
        C::from_gray(220)
    };
    let y = rect.center().y;
    if total <= 31 && remaining >= total as f32 * 3.1 {
        let step = (remaining + 1.5) / total as f32;
        for i in 0..total {
            let color = if i < done {
                accent
            } else if i == done && matches!(task.status, Status::Running | Status::PauseAfter) {
                dim.lerp_to_gamma(accent, 0.42)
            } else {
                dim
            };
            ui.painter().rect_filled(
                slot(rect.left() + i as f32 * step, y, step - 1.5, 10.),
                1.5,
                color,
            );
        }
    } else {
        let bar = slot(rect.left(), y, remaining, 7.);
        ui.painter().rect_filled(bar, 3, dim);
        if done > 0 {
            ui.painter().rect_filled(
                Rect::from_min_size(
                    bar.min,
                    vec2(
                        bar.width() * (done.min(total) as f32 / total as f32),
                        bar.height(),
                    ),
                ),
                3,
                accent,
            );
        }
    }
}

fn primary(ui: &Ui, rect: Rect, t: &Task) -> Response {
    let action = t.primary;
    let c = chrome::colors();
    let amber = action == Action::Usb;
    let fg = if amber { Status::Usb.color(ui) } else { c.text };
    let text = action.label();
    let font = FontId::proportional(12.5);
    let width = (size(ui, text, font.clone()) + 41.).min(rect.width());
    let button = Rect::from_min_size(rect.min, vec2(width, rect.height()));
    let response = hit(ui, button, ("primary", text), text);
    let hover = response.hovered() || response.has_focus();
    let fill = if amber {
        fg.gamma_multiply(if hover { 0.20 } else { 0.11 })
    } else if hover {
        c.hover
    } else {
        c.control
    };
    ui.painter().rect_filled(button, 7, fill);
    ui.painter().rect_stroke(
        button,
        7,
        Stroke::new(
            1_f32,
            if amber {
                fg.gamma_multiply(0.24)
            } else {
                c.line
            },
        ),
        StrokeKind::Inside,
    );
    let ic = match action {
        Action::Usb => Icon::Usb,
        Action::Resume => Icon::Play,
        Action::Edit => Icon::Clock,
        _ if t.status == Status::Queued => Icon::Stack,
        _ => Icon::Eye,
    };
    icon(ui, button.left_center() + vec2(17., 0.), ic, fg);
    line(
        ui,
        slot(button.left() + 30., button.center().y, width - 33., 18.),
        text,
        font,
        fg,
    );
    response
}

fn menu(ui: &Ui, rect: Rect, t: &Task, can_start: bool) -> Option<Action> {
    let c = chrome::colors();
    let r = hit(ui, rect, "actions", "Действия").on_hover_text("Действия");
    if r.hovered() || r.has_focus() {
        ui.painter().rect_filled(rect, 7, c.hover);
    }
    icon(ui, rect.center(), Icon::More, c.muted);
    let mut choice = None;
    egui::Popup::menu(&r).show(|ui| {
        ui.set_min_width(177.);
        ui.spacing_mut().interact_size.y = 29.;
        let mut option = |a: Action| {
            if ui.button(a.label()).clicked() {
                choice = Some(a);
                ui.close();
            }
        };
        option(Action::Open);
        if matches!(t.target.key, Key::Plan(_)) {
            option(Action::Steps);
            option(Action::Days);
        }
        if t.report.is_some() {
            option(Action::Report);
        }
        if can_start {
            option(Action::Start);
        }
    });
    choice
}

fn card<'a>(
    ui: &mut Ui,
    area: Rect,
    group: &[&'a Task],
    frames: &mut Frames<'_>,
    body_h: f32,
    extra_h: f32,
    view: View,
) -> Option<(&'a Task, Action)> {
    let c = chrome::colors();
    let t = group[0];
    let compact = area.width() < 406. || body_h < 185.;
    let pad = if compact { 13. } else { 18. };
    let with_phone = view != View::NoPreview && !t.target.serial.is_empty();
    let preview_w = if compact { 68. } else { 96. };
    let body = Rect::from_min_size(area.min, vec2(area.width(), body_h));
    let frame = Rect::from_center_size(
        pos2(body.left() + pad + preview_w / 2., body.center().y),
        vec2(preview_w, body.height() - if compact { 22. } else { 32. }),
    );
    let left = if with_phone {
        frame.right()
    } else {
        area.left()
    } + pad;
    let right = area.right() - pad;
    let w = right - left;
    let accent = t.status.color(ui);
    let mut choice = None;
    let canvas = ui.painter();
    let base = if ui.visuals().dark_mode {
        C::from_rgb(27, 28, 30)
    } else {
        c.surface
    };
    canvas.rect_filled(area, 14, base);
    if t.status == Status::Usb {
        canvas.rect_filled(area, 14, accent.gamma_multiply(0.025));
    }
    canvas.rect_stroke(
        area,
        14,
        Stroke::new(
            1_f32,
            if ui.visuals().dark_mode {
                C::from_gray(50)
            } else {
                c.line
            },
        ),
        StrokeKind::Inside,
    );
    let description = slot(left, body.top() + body_h * 0.35, w, body_h * 0.64);
    let full = format!(
        "{} · {} · {} · {}",
        t.name,
        t.title,
        t.status.label(),
        t.stage
    );
    let details = hit(ui, description, "details", &full).on_hover_text(&full);
    let preview = with_phone.then(|| {
        let hint = frames.phone(ui, frame, t, false).unwrap_or("Открыть сеанс");
        hit(ui, frame, "preview", &full).on_hover_text(hint)
    });
    if details.clicked() || preview.as_ref().is_some_and(Response::clicked) {
        // Opening the card is read-only. Actions such as Resume require the labelled button.
        let action = if t.primary == Action::Observe {
            Action::Observe
        } else {
            Action::Open
        };
        choice = Some((t, action));
    }

    let y = body.top() + if compact { 23. } else { 31. };
    let state_font = FontId::proportional(if compact { 11.5 } else { 12. });
    let sw = size(ui, t.status.label(), state_font.clone()) + 21.;
    let name_font = chrome::bold(ui, if compact { 16. } else { 19. });
    let name_color = if details.hovered() || preview.as_ref().is_some_and(Response::hovered) {
        accent
    } else {
        c.text
    };
    line(
        ui,
        slot(left, y, w - sw - 6., 24.),
        &t.name,
        name_font,
        name_color,
    );
    icon(ui, pos2(right - sw + 7., y), t.status.icon(), accent);
    line(
        ui,
        slot(right - sw + 19., y, sw - 17., 17.),
        t.status.label(),
        state_font,
        accent,
    );
    let desc_y = body.top() + body_h * 0.37;
    line(
        ui,
        slot(left, desc_y, w, 18.),
        &t.title,
        chrome::bold(ui, if compact { 13. } else { 14.5 }),
        c.text,
    );
    line(
        ui,
        slot(left, desc_y + if compact { 18. } else { 21. }, w, 17.),
        &t.stage,
        FontId::proportional(if compact { 12. } else { 13. }),
        c.muted,
    );
    progress(ui, slot(left, body.top() + body_h * 0.642, w, 18.), t);
    let bottom = body.bottom() - if compact { 26. } else { 35. };
    let bh = if compact { 29. } else { 33. };
    if primary(ui, slot(left, bottom, w - 38., bh), t).clicked() {
        choice = Some((t, t.primary));
    }
    let available = !frames.demo && super::transport(frames.rows, &t.target.serial).is_some();
    if let Some(action) = menu(ui, slot(right - 30., bottom, 30., bh), t, available) {
        choice = Some((t, action));
    }

    // Align neighbouring cards with a queue. Use the spare strip for the session time.
    let note = group.len() == 1 && area.height() > body_h + 1.;
    let secondary = if note { group } else { &group[1..] };
    for (index, other) in secondary.iter().enumerate() {
        let y = body.bottom() + extra_h * (index as f32 + 0.5);
        let row = slot(area.left() + 1., y, area.width() - 2., extra_h);
        let color = if note {
            c.muted
        } else {
            other.status.color(ui)
        };
        let hint = format!(
            "{} · {} · {}",
            other.status.label(),
            other.title,
            other.stage
        );
        let hint = if note { other.note.clone() } else { hint };
        let r = hit(ui, row, ("also", &other.target), &hint).on_hover_text(hint);
        if r.hovered() {
            canvas.rect_filled(row.shrink(2.), 7, c.hover);
        }
        canvas.hline(row.x_range(), row.top(), Stroke::new(1_f32, c.line));
        let x = row.left() + pad;
        icon(
            ui,
            pos2(x + 7., y),
            if note {
                Icon::Clock
            } else {
                other.status.icon()
            },
            color,
        );
        let font = FontId::proportional(12.);
        let mut left = x + 21.;
        if !note {
            let width = size(ui, other.status.label(), font.clone()) + 3.;
            line(
                ui,
                slot(left, y, width, 17.),
                other.status.label(),
                font.clone(),
                color,
            );
            left += width + 7.;
        }
        line(
            ui,
            slot(left, y, right - left - 22., 17.),
            if note { &other.note } else { &other.title },
            font,
            if note { c.muted } else { c.text },
        );
        icon(ui, pos2(right - 6., y), Icon::Arrow, c.muted);
        if r.clicked() {
            choice = Some((*other, Action::Open));
        }
    }
    choice
}

pub(crate) fn grid<'a>(
    ui: &mut Ui,
    groups: &[Vec<&'a Task>],
    frames: &mut Frames<'_>,
    view: View,
) -> Option<(&'a Task, Action)> {
    let w = ui.available_width();
    let compact = view != View::Normal;
    let columns = if compact {
        let minimum = if view == View::NoPreview { 243. } else { 321. };
        ((w + 10.) / (minimum + 10.)).floor().clamp(1., 5.) as usize
    } else if w >= 1164. && groups.len() > 4 {
        3
    } else if w >= 678. {
        2
    } else {
        1
    };
    let columns = columns.min(groups.len()).max(1);
    let small = compact || ui.ctx().screen_rect().height() < 630.;
    let gap = if small { 10. } else { 14. };
    let width = ((w - gap * (columns - 1) as f32) / columns as f32).min(if columns == 1 {
        650.
    } else {
        590.
    });
    let height = ui.ctx().screen_rect().height();
    let body = if compact {
        150.
    } else {
        ((height - 261.) * 0.5)
            .round()
            .clamp(150., if width < 406. { 190. } else { 236. })
    };
    let extra = if small { 29. } else { 36. };
    let mut choice = None;
    for (i, chunk) in groups.chunks(columns).enumerate() {
        if i > 0 {
            ui.add_space(gap - ui.spacing().item_spacing.y);
        }
        let extras = chunk.iter().map(|g| g.len() - 1).max().unwrap_or(0);
        let (_, row) = ui.allocate_space(vec2(w, body + extra * extras as f32));
        for (index, group) in chunk.iter().enumerate() {
            let area = Rect::from_min_size(
                row.min + vec2(index as f32 * (width + gap), 0.),
                vec2(width, row.height()),
            );
            if !ui.is_rect_visible(area) {
                continue;
            }
            // The row already advanced the layout. Painting a phone must not move its cursor.
            let mut cell = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(("phone", &group[0].target))
                    .max_rect(area),
            );
            let rows = (group.len() - 1).max(usize::from(extras > 0));
            let r = Rect::from_min_size(area.min, vec2(width, body + extra * rows as f32));
            if let Some(clicked) = card(&mut cell, r, group, frames, body, extra, view) {
                choice = Some(clicked);
            }
        }
    }
    choice
}

fn session_header(ui: &mut Ui, task: &Task, rows: &[serde_json::Value]) {
    let c = chrome::colors();
    let compact = ui.ctx().screen_rect().height() < 630.;
    let model = match task.target.key {
        Key::Demo(i) => demo::model(i),
        _ => rows
            .iter()
            .find(|r| r["serial"] == task.target.serial)
            .and_then(|r| r["model"].as_str())
            .unwrap_or_default(),
    };
    let phone = if model.is_empty() || task.name.contains(model) {
        task.name.clone()
    } else {
        format!("{} · {model}", task.name)
    };
    let state = task.status;
    let color = state.color(ui);
    let font = FontId::proportional(13.);
    let sw = size(ui, state.label(), font.clone()) + 22.;
    let (_, bar) = ui.allocate_space(vec2(ui.available_width(), 20.));
    let y = bar.center().y;
    line(
        ui,
        slot(bar.left(), y, bar.width() - sw - 10., 20.),
        &phone,
        font.clone(),
        c.muted,
    );
    icon(ui, pos2(bar.right() - sw + 7., y), state.icon(), color);
    line(
        ui,
        slot(bar.right() - sw + 19., y, sw - 17., 20.),
        state.label(),
        font,
        color,
    );
    if !compact {
        ui.add_space(3.);
    }
    ui.label(
        egui::RichText::new(&task.title).font(chrome::bold(ui, if compact { 18. } else { 21. })),
    );
    let (_, rect) = ui.allocate_space(vec2(ui.available_width(), if compact { 20. } else { 26. }));
    progress(ui, rect, task);
    ui.label(egui::RichText::new(&task.stage).color(
        if matches!(state, Status::Attention | Status::Usb) {
            color
        } else {
            c.text
        },
    ));
    ui.add_space(if compact { 2. } else { 6. });
}

pub(super) fn inspector(
    ui: &mut Ui,
    task: &Task,
    frames: &mut Frames<'_>,
    screens: bool,
    enable: &mut bool,
    content: impl FnOnce(&mut Ui),
) {
    let c = chrome::colors();
    let w = ui.available_width();
    let wide = w >= 682. && !task.target.serial.is_empty();
    let compact = ui.ctx().screen_rect().height() < 630.;
    let side = (w * 0.34).min(360.).min(w - 482.);
    let height = if compact { 340. } else { 428. };
    let frame = chrome::surface()
        .corner_radius(14)
        .inner_margin(if compact { 14 } else { 19 });
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 12.;
        if wide {
            let (_, area) = ui.allocate_space(vec2(side, height));
            let p = ui.painter();
            p.rect_filled(area, 14, c.surface);
            p.rect_filled(area, 14, task.status.color(ui).gamma_multiply(0.035));
            p.rect_stroke(area, 14, Stroke::new(1_f32, c.line), StrokeKind::Inside);
            let slot = Rect::from_min_max(area.min + vec2(12., 17.), area.max - vec2(12., 50.));
            let failure = frames.phone(ui, slot, task, true);
            if !frames.demo
                && !screens
                && super::transport(frames.rows, &task.target.serial).is_some()
            {
                let button =
                    Rect::from_center_size(area.center_bottom() - vec2(0., 26.), vec2(154., 31.));
                let r = hit(ui, button, "enable", "Показать экран");
                p.rect_filled(button, 7, if r.hovered() { c.hover } else { c.control });
                icon(ui, button.left_center() + vec2(18., 0.), Icon::Eye, c.text);
                p.text(
                    button.center() + vec2(10., 0.),
                    Align2::CENTER_CENTER,
                    "Показать экран",
                    FontId::proportional(13.),
                    c.text,
                );
                *enable = r.clicked();
            } else {
                let label = if let Some(hint) = failure {
                    ui.interact(slot, ui.id().with("screen-unavailable"), Sense::hover())
                        .on_hover_text(hint);
                    "Не удалось получить кадр"
                } else if frames.demo {
                    "Демонстрация"
                } else if super::transport(frames.rows, &task.target.serial).is_none() {
                    "Экран недоступен"
                } else {
                    "Только просмотр"
                };
                p.text(
                    area.center_bottom() - vec2(0., 24.),
                    Align2::CENTER_CENTER,
                    label,
                    FontId::proportional(12.),
                    c.muted,
                );
            }
        }
        ui.vertical(|ui| {
            ui.set_width(ui.available_width());
            frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                if wide {
                    ui.set_min_height(height - if compact { 30. } else { 40. });
                }
                session_header(ui, task, frames.rows);
                content(ui);
            });
        });
    });
}
