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

pub(super) const HEIGHT: f32 = 30.;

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

fn cells(ui: &Ui, rect: Rect, labels: [&str; 5], status: Color32, heading: bool) {
    let mut x = rect.left();
    for (i, (width, label)) in widths(rect.width()).into_iter().zip(labels).enumerate() {
        let cell = Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(width, rect.height()));
        x += width;
        let left = i == 1 || i == 2;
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
            super::chrome::bold(ui, 13.)
        } else {
            FontId::proportional(14.)
        };
        let color = if i == 2 {
            status
        } else {
            ui.visuals().text_color()
        };
        let painter = ui
            .painter()
            .with_clip_rect(cell.shrink(2.).intersect(ui.clip_rect()));
        painter.text(pos, align, label, font, color);
    }
}

pub(super) fn header(ui: &mut Ui, width: f32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, HEIGHT), egui::Sense::hover());
    ui.painter().rect_filled(rect, 3., Color32::from_gray(49));
    cells(
        ui,
        rect,
        [
            "[✓]",
            "Устройство",
            "Связь и готовность",
            "Заряд",
            "Свежесть",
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
            } else if response.hovered() || response.has_focus() {
                Color32::from_gray(45)
            } else {
                Color32::from_gray(32)
            };
            ui.painter().rect_filled(rect, 2., fill);
            if self.current || response.has_focus() {
                ui.painter().rect_stroke(
                    rect,
                    2.,
                    ui.visuals().selection.stroke,
                    egui::StrokeKind::Inside,
                );
            }
            cells(
                ui,
                rect,
                [
                    if self.checked { "✓" } else { "" },
                    self.name,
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
