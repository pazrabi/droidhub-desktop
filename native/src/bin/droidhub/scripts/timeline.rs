//! Read-only action history shared by live sessions, demos and reports.
use super::{
    cards::{icon, line, Icon},
    chrome, Status,
};
use chrono::{DateTime, Local};
use eframe::egui::{self, pos2, vec2, FontId, Rect, RichText};

pub(crate) struct Row<'a> {
    pub phone: Option<&'a str>,
    pub step_id: Option<&'a str>,
    pub status: &'a str,
    pub code: Option<&'a str>,
    pub created_at: i64,
}

fn format_event_time(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let utc = if ts >= 10_000_000_000 {
        DateTime::from_timestamp_millis(ts)
    } else {
        DateTime::from_timestamp(ts, 0)
    };
    utc.map(|t| t.with_timezone(&Local).format("%H:%M:%S").to_string())
        .unwrap_or_default()
}

pub(crate) fn render<'a>(
    ui: &mut egui::Ui,
    events: impl DoubleEndedIterator<Item = Row<'a>>,
    id_salt: impl std::hash::Hash,
    max_height: f32,
) {
    render_with_live(ui, events, None, id_salt, max_height);
}

pub(crate) fn render_with_live<'a>(
    ui: &mut egui::Ui,
    events: impl DoubleEndedIterator<Item = Row<'a>>,
    live_step: Option<&str>,
    id_salt: impl std::hash::Hash,
    max_height: f32,
) {
    let live_label = live_step.map(str::trim).filter(|s| !s.is_empty());
    let mut latest = events.rev().peekable();
    if live_label.is_none() && latest.peek().is_none() {
        ui.weak("Для этого запуска пока нет записанных действий.");
        return;
    }

    egui::ScrollArea::vertical()
        .id_salt(id_salt)
        // The parent can scroll the whole section into view. Avoid a two-row
        // viewport when the history opens near the bottom of a short window.
        .min_scrolled_height(max_height)
        .max_height(max_height)
        .show(ui, |ui| {
            let c = chrome::colors();
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 3.;
            if let Some(label) = live_label {
                let color = Status::Running.color(ui);
                let (_, row) = ui.allocate_space(vec2(ui.available_width(), 31.));
                let at = |x| pos2(x, row.center().y);
                ui.painter().rect_filled(row, 6, color.gamma_multiply(0.09));
                let end = row.right() - 8.;
                let state_w = if row.width() > 350. { 96. } else { 0. };
                icon(ui, at(row.left() + 14.), Icon::Live, color);
                line(
                    ui,
                    Rect::from_min_max(
                        pos2(row.left() + 30., row.top()),
                        row.max - vec2(row.right() - end + state_w + 5., 0.),
                    ),
                    label,
                    chrome::bold(ui, 13.),
                    c.text,
                );
                if state_w > 0. {
                    line(
                        ui,
                        Rect::from_min_size(pos2(end - state_w, row.top()), vec2(state_w, 31.)),
                        "Идёт",
                        FontId::proportional(11.5),
                        color,
                    );
                }
            }
            // Keep the most recent event above the fold, including on long runs.
            for ev in latest {
                let (glyph, color, state) = match ev.status {
                    "succeeded" | "ok" => (Icon::Check, Status::Running.color(ui), "Выполнено"),
                    "failed" | "error" => (Icon::Alert, c.error, "Ошибка"),
                    "cancelled" => (Icon::Close, Status::Attention.color(ui), "Отменено"),
                    "skipped" => (Icon::Arrow, c.muted, "Пропущено"),
                    "running" | "started" => (Icon::Live, Status::Running.color(ui), "Выполняется"),
                    "queued" => (Icon::Stack, Status::Queued.color(ui), "В очереди"),
                    _ => (Icon::Clock, c.muted, "Записано"),
                };
                let label = ev
                    .step_id
                    .filter(|s| !s.is_empty())
                    .map(crate::history::step_title)
                    .unwrap_or("Итог запуска");
                let live = matches!(ev.status, "running" | "started");
                let (_, row) = ui.allocate_space(vec2(ui.available_width(), 31.));
                let at = |x| pos2(x, row.center().y);
                if live {
                    ui.painter().rect_filled(row, 6, color.gamma_multiply(0.09));
                }
                let time = format_event_time(ev.created_at);
                let end = row.right() - if time.is_empty() { 8. } else { 77. };
                let state_w = if row.width() > 350. { 96. } else { 0. };
                icon(ui, at(row.left() + 14.), glyph, color);
                let mut x = row.left() + 30.;
                if let Some(phone) = ev.phone {
                    let width = (row.width() * 0.26).min(188.);
                    line(
                        ui,
                        Rect::from_min_size(pos2(x, row.top()), vec2(width - 9., 31.)),
                        phone,
                        FontId::proportional(12.5),
                        c.muted,
                    );
                    x += width;
                }
                line(
                    ui,
                    Rect::from_min_max(
                        pos2(x, row.top()),
                        row.max - vec2(row.right() - end + state_w + 5., 0.),
                    ),
                    label,
                    if live {
                        chrome::bold(ui, 13.)
                    } else {
                        FontId::proportional(13.)
                    },
                    c.text,
                );
                if state_w > 0. {
                    line(
                        ui,
                        Rect::from_min_size(pos2(end - state_w, row.top()), vec2(state_w, 31.)),
                        state,
                        FontId::proportional(11.5),
                        if live || matches!(glyph, Icon::Alert | Icon::Close) {
                            color
                        } else {
                            c.muted
                        },
                    );
                }
                ui.painter().text(
                    at(row.right() - 8.),
                    egui::Align2::RIGHT_CENTER,
                    time,
                    FontId::monospace(11.5),
                    c.muted,
                );
                if let Some(code) = ev.code.filter(|c| !c.is_empty()) {
                    ui.indent(("step-reason", ev.created_at, row.top().to_bits()), |ui| {
                        ui.label(
                            RichText::new(crate::history::explanation(code))
                                .size(12.)
                                .color(if matches!(glyph, Icon::Alert) {
                                    c.error
                                } else {
                                    c.muted
                                }),
                        )
                        .on_hover_text(code);
                    });
                }
            }
        });
}
