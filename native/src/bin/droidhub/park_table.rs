use eframe::egui::{self, Align2, Color32, FontId, Rect, Ui};

pub(super) fn row_keys(ui: &Ui, rows: &[&serde_json::Value]) -> Vec<egui::Id> {
    let mut occurrences = std::collections::HashMap::new();
    rows.iter()
        .map(|r| {
            let id = ui.make_persistent_id((
                "phone-row",
                r["serial"].as_str(),
                r["transport"].as_str(),
                r["usb"].as_str(),
            ));
            let n = occurrences.entry(id).or_insert(0usize);
            *n += 1;
            if *n == 1 {
                id
            } else {
                id.with(*n)
            }
        })
        .collect()
}

pub(super) const HEIGHT: f32 = 38.;

pub(super) fn widths(width: f32) -> [f32; 5] {
    let extra = (width - 461.).max(0.);
    let fixed = |min: f32, delta: f32| min + delta * (extra / 191.).min(1.);
    let check = fixed(36., 6.);
    let charge = fixed(65., 15.);
    let seen = fixed(90., 30.);
    let flexible = width - check - charge - seen;
    let device = 140. + (flexible - 270.) * 4. / 7.;
    [check, device, flexible - device, charge, seen]
}

fn cells(ui: &Ui, rect: Rect, labels: [&str; 6], status: Color32, heading: bool) {
    let mut x = rect.left();
    let [check, device, status_width, charge, seen] = widths(rect.width());
    let serial = if rect.width() >= 800. {
        (device * 0.45).min(230.)
    } else {
        0.
    };
    for (i, (width, label)) in [check, device - serial, serial, status_width, charge, seen]
        .into_iter()
        .zip(labels)
        .enumerate()
    {
        if width == 0. {
            continue;
        }
        let cell = Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(width, rect.height()));
        x += width;
        let left = matches!(i, 1..=3);
        let align = if left {
            Align2::LEFT_CENTER
        } else {
            Align2::CENTER_CENTER
        };
        let pos = if left {
            cell.left_center() + egui::vec2(4., 0.)
        } else {
            cell.center()
        };
        let font = if heading {
            super::chrome::bold(ui, 12.5)
        } else if matches!(i, 2 | 4 | 5) {
            FontId::monospace(12.5)
        } else {
            FontId::proportional(13.5)
        };
        let color = if heading || matches!(i, 2 | 5) {
            crate::chrome::colors().muted
        } else if i == 3 {
            status
        } else {
            ui.visuals().text_color()
        };
        let painter = ui
            .painter()
            .with_clip_rect(cell.shrink(2.).intersect(ui.clip_rect()));
        if left {
            let text_pos = if !heading && i == 3 {
                painter.circle_filled(pos + egui::vec2(4., 0.), 3., status);
                pos + egui::vec2(12., 0.)
            } else {
                pos
            };
            let used_left = if !heading && i == 3 { 20. } else { 10. };
            let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), font, color);
            job.wrap = egui::text::TextWrapping::truncate_at_width((width - used_left).max(1.));
            let galley = painter.layout_job(job);
            painter.galley(
                text_pos - egui::vec2(0., galley.size().y * 0.5),
                galley,
                color,
            );
        } else {
            painter.text(pos, align, label, font, color);
        }
    }
}

pub(super) fn header(ui: &mut Ui, width: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, HEIGHT), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, 6., crate::chrome::colors().control);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom(),
        egui::Stroke::new(1_f32, crate::chrome::colors().line),
    );
    cells(
        ui,
        rect,
        [
            "",
            "Устройство",
            "Серийный №",
            "Состояние",
            "Заряд",
            "Обновлено",
        ],
        ui.visuals().text_color(),
        true,
    );
}

pub(super) struct Row<'a> {
    pub name: &'a str,
    pub serial: &'a str,
    pub status: &'a str,
    pub color: Color32,
    pub charge: &'a str,
    pub seen: &'a str,
    pub checked: bool,
    pub current: bool,
}

impl Row<'_> {
    pub fn show(&self, ui: &mut Ui, width: f32, id: egui::Id) -> (egui::Response, bool) {
        let (_, rect) = ui.allocate_space(egui::vec2(width, HEIGHT));
        let response = ui.interact(rect, id, egui::Sense::click());
        let check = response
            .interact_pointer_pos()
            .is_some_and(|p| p.x < rect.left() + widths(width)[0]);
        if ui.is_rect_visible(rect) {
            let fill = if self.checked {
                ui.visuals().selection.bg_fill
            } else if self.current || response.hovered() || response.has_focus() {
                crate::chrome::colors().hover
            } else {
                crate::chrome::colors().surface
            };
            ui.painter().rect_filled(rect, 6., fill);
            ui.painter().hline(
                rect.x_range(),
                rect.bottom(),
                egui::Stroke::new(1_f32, crate::chrome::colors().line.gamma_multiply(0.55)),
            );
            let center = rect.left_center() + egui::vec2(widths(width)[0] * 0.5, 0.);
            let box_rect = Rect::from_center_size(center, egui::vec2(15., 15.));
            if self.checked {
                ui.painter()
                    .rect_filled(box_rect, 4., crate::chrome::colors().primary);
                ui.painter().add(egui::Shape::line(
                    vec![
                        center + egui::vec2(-4., 0.),
                        center + egui::vec2(-1., 3.),
                        center + egui::vec2(4., -3.),
                    ],
                    egui::Stroke::new(1.7_f32, crate::chrome::colors().canvas),
                ));
            } else {
                ui.painter().rect_stroke(
                    box_rect,
                    4.,
                    egui::Stroke::new(1_f32, crate::chrome::colors().line),
                    egui::StrokeKind::Inside,
                );
            }
            if self.current || response.has_focus() {
                let bar = Rect::from_min_size(
                    egui::pos2(rect.left() + 2., rect.center().y - 9.),
                    egui::vec2(2.5, 18.),
                );
                ui.painter()
                    .rect_filled(bar, 1.5, crate::chrome::colors().primary);
            }
            cells(
                ui,
                rect,
                [
                    "",
                    self.name,
                    self.serial,
                    self.status,
                    self.charge,
                    self.seen,
                ],
                self.color,
                false,
            );
        }
        let response = response.on_hover_text(format!(
            "{} · {}\n{} · {} · {}",
            self.name, self.serial, self.status, self.charge, self.seen
        ));
        (response, check)
    }
}

#[test]
fn columns_match_desktop_at_minimum_and_normal_width() {
    assert_eq!(widths(461.), [36., 140., 130., 65., 90.]);
    assert_eq!(widths(652.), [42., 220., 190., 80., 120.]);
    for w in 461..1200 {
        let c = widths(w as f32);
        assert!(c[1] >= 140. && c[2] >= 130.);
        assert!((c.iter().sum::<f32>() - w as f32).abs() < 0.001);
    }
}
