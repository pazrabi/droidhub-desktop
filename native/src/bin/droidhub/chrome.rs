use super::Park;
use eframe::egui::{self, vec2, Align2, Color32 as C, FontId, Rect, RichText, Stroke};
const MUTED: C = C::from_gray(154);
const TEXT: C = C::from_gray(236);
// Use a system face for titles, retaining egui's glyph fallbacks and headless defaults.
fn install_titles(ctx: &egui::Context) {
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
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
    ];
    let Some(data) = paths.iter().find_map(|path| std::fs::read(path).ok()) else {
        return;
    };
    let mut defs = egui::FontDefinitions::default();
    let mut names = defs.families[&egui::FontFamily::Proportional].clone();
    defs.font_data
        .insert("dh-title".into(), egui::FontData::from_owned(data).into());
    names.insert(0, "dh-title".into());
    defs.families
        .insert(egui::FontFamily::Name("dh-title".into()), names);
    ctx.set_fonts(defs);
}

pub(super) fn bold(ui: &egui::Ui, size: f32) -> FontId {
    let family = egui::FontFamily::Name("dh-title".into());
    if ui.fonts(|f| f.families().contains(&family)) {
        FontId::new(size, family)
    } else {
        FontId::proportional(size)
    }
}

pub(super) fn theme(ctx: &egui::Context) {
    install_titles(ctx);
    let mut v = egui::Visuals::dark();
    v.panel_fill = C::from_gray(24);
    v.window_fill = C::from_gray(36);
    v.extreme_bg_color = C::from_gray(20);
    v.selection.bg_fill = C::from_rgb(29, 44, 68);
    v.selection.stroke = Stroke::new(1_f32, C::from_rgb(75, 139, 244));
    v.widgets.noninteractive.fg_stroke.color = TEXT;
    v.widgets.noninteractive.bg_stroke.color = C::from_gray(43);
    for (w, gray) in [
        (&mut v.widgets.inactive, 44),
        (&mut v.widgets.hovered, 49),
        (&mut v.widgets.active, 52),
    ] {
        w.bg_fill = C::from_gray(gray);
        w.weak_bg_fill = w.bg_fill;
        w.fg_stroke.color = TEXT;
        w.corner_radius = 6.into();
    }
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = vec2(6., 6.);
        s.spacing.button_padding = vec2(9., 5.);
        s.spacing.interact_size.y = 26.;
        for (style, size) in [
            (egui::TextStyle::Body, 14.),
            (egui::TextStyle::Button, 14.),
            (egui::TextStyle::Heading, 20.),
            (egui::TextStyle::Small, 12.),
        ] {
            s.text_styles.insert(style, FontId::proportional(size));
        }
    });
}
const WARNING: C = C::from_rgb(226, 158, 91);

pub(super) fn tile_title(
    ui: &mut egui::Ui,
    name: &str,
    serial: &str,
    ready: bool,
    battery: Option<(u8, bool)>,
    charge_hint: impl FnOnce() -> String,
) -> egui::Response {
    let (rect, hit) = ui.allocate_exact_size(vec2(148., 20.), egui::Sense::click());
    let mut right = rect.right();
    let mut tooltip = format!("{name} · {serial}");
    if let Some((level, stale)) = battery {
        let color = match level {
            _ if stale => MUTED,
            0..=15 => C::LIGHT_RED,
            16..=30 => WARNING,
            _ => MUTED,
        };
        let charge = ui.painter().text(
            rect.right_center(),
            Align2::RIGHT_CENTER,
            format!("{level}%"),
            FontId::proportional(14.),
            color,
        );
        right = charge.left() - 6.;
        if hit.hovered() {
            tooltip.push_str(" · ");
            tooltip.push_str(&charge_hint());
        }
    }
    let text = RichText::new(name)
        .font(bold(ui, 15.))
        .color(if ready { TEXT } else { MUTED });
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
            ui.spacing_mut().item_spacing.x = 2.;
            ui.visuals_mut().widgets.inactive.corner_radius = 3.into();
            ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::new(1_f32, C::from_gray(86));
            let changed = ui
                .add_enabled(local, egui::Checkbox::without_text(checked))
                .changed();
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
        "Ожидание" | "Нет связи" | "Пауза" => MUTED,
        "Нет допуска" => WARNING,
        "Видео" | "Снимок" | "Готов" if *checked => C::from_rgb(75, 139, 244),
        "Видео" | "Снимок" | "Готов" => C::from_rgb(94, 194, 138),
        _ => fallback,
    };
    let font = FontId::proportional(14.);
    let size = ui
        .painter()
        .layout_no_wrap(state.to_owned(), font.clone(), color)
        .size();
    if size.x + 27. > area.width() {
        area = ui
            .allocate_exact_size(vec2(148., 16.), egui::Sense::hover())
            .0;
    }
    let hit = ui.interact(area, ui.next_auto_id().with("status"), egui::Sense::click());
    let painter = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
    let end = area.right_center() - vec2(5., 0.);
    painter.circle_filled(end - vec2(size.x + 7., 0.), 4., color);
    painter.text(end, Align2::RIGHT_CENTER, state, font, color);
    (changed, hit.on_hover_cursor(egui::CursorIcon::PointingHand))
}

pub(super) fn empty_grid(ui: &mut egui::Ui, empty: bool, height: f32) {
    let (heading, hint) = if empty {
        (
            "Нет подключенных\nUSB-устройств",
            "Подключите телефон по USB и разрешите\nотладку на его экране.",
        )
    } else {
        (
            "Нет устройств, соответствующих\nфильтру",
            "Измените поиск, статус или группу.",
        )
    };
    ui.add_space((height * 0.43 - 96.).max(0.));
    ui.vertical_centered(|ui| {
        phone_icon(ui);
        ui.add_space(13.);
        ui.label(RichText::new(heading).font(bold(ui, 19.)));
        ui.add_space(5.);
        ui.label(RichText::new(hint).size(17.).color(MUTED));
    });
}
fn row(ui: &mut egui::Ui, id: usize, title: &str, active: bool, count: usize) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), if id < 5 { 33. } else { 27. }),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, active, title)
    });
    let p = ui.painter();
    let color = if active || response.hovered() {
        TEXT
    } else {
        MUTED
    };
    if active || response.hovered() {
        p.rect_filled(rect, 7, C::from_gray(if active { 52 } else { 44 }));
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
            p.circle_stroke(at(8., 8.), 4.5, stroke);
            p.circle_stroke(at(8., 8.), 1.5, stroke);
            for i in 0..8 {
                let d = egui::Vec2::angled(i as f32 * std::f32::consts::FRAC_PI_4);
                p.line_segment([at(8., 8.) + 4.5 * d, at(8., 8.) + 7. * d], stroke);
            }
        }
        _ => {
            p.circle_stroke(at(8., 8.), 6., stroke);
            p.text(
                at(8., 8.),
                Align2::CENTER_CENTER,
                "i",
                FontId::proportional(12.),
                color,
            );
        }
    }
    p.text(
        rect.left_center() + vec2(36., 0.),
        Align2::LEFT_CENTER,
        title,
        if active {
            bold(ui, 15.)
        } else {
            FontId::proportional(16.)
        },
        color,
    );
    if count > 0 {
        let badge_color = if id == 4 {
            C::from_rgb(75, 139, 244)
        } else {
            MUTED
        };
        p.text(
            rect.right_center() - vec2(10., 0.),
            Align2::RIGHT_CENTER,
            count.to_string(),
            FontId::proportional(12.),
            badge_color,
        );
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}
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
fn sidebar_screen_badge_uses_accent_color() {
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
    assert_eq!(found_park, Some(MUTED));
    assert_eq!(found_screen, Some(C::from_rgb(75, 139, 244)));
}
impl Park {
    pub(super) fn footer_summary(&self) -> String {
        if self.demo {
            return format!("Демо · {}", adb_summary(&self.rows, 0, 0));
        }
        if self.snapshot.is_some() {
            return "Фоновый монитор".into();
        }
        if self.error.is_some() {
            return if self.tools.paths.adb.is_some() {
                "USB · Ошибка чтения списка ADB"
            } else {
                "USB · ADB не найден"
            }
            .into();
        }
        if self.updated.is_none() {
            return "Поиск устройств…".into();
        }
        adb_summary(
            &self.rows,
            self.screens.running_count(),
            self.screens.queued_count(),
        )
    }

    pub(super) fn navigation(&mut self, ctx: &egui::Context, pages: &[&str], allowed: bool) {
        if matches!(self.page, 4..=8)
            && !self.settings.open
            && !self.settings.paths
            && self.wizard.is_none()
            && !self.settings.help
            && !self.settings.lab_open()
            && !self.passport
            && !ctx.wants_keyboard_input()
            && !egui::Popup::is_any_open(ctx)
            && ctx.input(|i| i.key_pressed(egui::Key::Escape))
        {
            self.page = 0;
        }
        egui::SidePanel::left("navigation")
            .exact_width(216.)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(C::from_gray(31))
                    .inner_margin(egui::Margin::symmetric(10, 14))
                    .stroke(Stroke::new(1_f32, C::from_gray(43))),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 5.;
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
                    ui.image((logo.id(), vec2(26., 26.)));
                    ui.label(RichText::new("DroidHub").font(bold(ui, 19.)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("•••", |ui| {
                            if ui
                                .add_enabled(allowed, egui::Button::new("Пути к утилитам…"))
                                .clicked()
                            {
                                self.settings.paths = true;
                                ui.close();
                            }
                            if ui.button("Настройка USB…").clicked() {
                                self.wizard = Some(Default::default());
                                ui.close();
                            }
                            if ui.button("Шлюз стенда · Симуляция…").clicked()
                            {
                                self.settings.open_lab();
                                ui.close();
                            }
                            if ui.button("Справка").clicked() {
                                self.settings.help = true;
                                ui.close();
                            }
                            ui.separator();
                            for (label, page) in [
                                ("Список устройств (USB)…", 7),
                                ("Удалённый сервер (Hub)…", 5),
                                ("Привязки USB и Hub…", 8),
                            ] {
                                if ui
                                    .add_enabled(allowed || page == 7, egui::Button::new(label))
                                    .clicked()
                                {
                                    self.page = page;
                                    ui.close();
                                }
                            }
                        });
                    });
                });
                ui.add_space(14.);
                for (id, title) in pages.iter().take(5).enumerate() {
                    let count = match id {
                        0 => self.rows.iter().filter(|r| r["status"] == "ready").count(),
                        4 => {
                            self.screens.running_count()
                                + self.wall.slot_count()
                                + self.opening.count()
                                + usize::from(self.viewer.as_ref().is_some_and(|v| v.running()))
                        }
                        _ => 0,
                    };
                    if row(ui, id, title, self.page == id, count) {
                        self.page = id;
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    if row(ui, 6, "Справка", self.settings.help, 0) {
                        self.settings.help = true;
                    }
                    if row(ui, 5, "Настройки", self.settings.open, 0) {
                        self.settings.open = true;
                    }
                    ui.separator();
                });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const PAGES: [&str; 9] = [
        "Парк",
        "Скрипты",
        "Сеть",
        "Хранилище",
        "Экран телефона",
        "Hub",
        "Диагностика USB",
        "Список устройств (USB)",
        "Привязки USB и Hub",
    ];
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
            // The active Python PreviewGrid keeps the four actions on a single line.
            // Table-only controls and the demo storage notice must not displace them.
            assert!(!before
                .iter()
                .any(|(t, p)| (t == "В памяти" || t == "Экран телефона") && p.x > 216.));
            let toolbar_y = |name: &str| before.iter().find(|(t, _)| t == name).unwrap().1.y;
            assert!((toolbar_y("Таблица") - toolbar_y("USB…")).abs() < 3.);
            if width >= 1040. {
                let mut last_x = 216.;
                let mut line = None;
                for name in [
                    "Закрыть окна",
                    "Прокси…",
                    "Запустить сценарий…",
                    "Открыть экраны",
                ] {
                    let pos = before.iter().find(|(t, _)| t == name).unwrap().1;
                    assert!(pos.x > last_x && pos.x < width - 260., "{name} {pos:?}");
                    assert!((pos.y - *line.get_or_insert(pos.y)).abs() <= 2., "{name}");
                    last_x = pos.x;
                }
            }
            let name = before.iter().find(|(t, _)| t == "Alpha").unwrap().1;
            let usb = before.iter().find(|(t, _)| t.trim() == "USB").unwrap().1;
            assert!(usb.x > name.x + 100.);
            let pos = egui::pos2(name.x + 9., usb.y + 5.);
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
            let status = before.iter().find(|(t, _)| t == "Ожидание").unwrap().1 + vec2(4., 5.);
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
            (5, false, 0),
            (6, false, 0),
            (7, false, 0),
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
    let blue = Stroke::new(1.7_f32, C::from_rgb(75, 139, 244));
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
        .fill(C::from_gray(36))
        .stroke(Stroke::new(1_f32, C::from_gray(46)))
        .corner_radius(11)
        .inner_margin(egui::Margin::symmetric(16, 12))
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
                    MUTED,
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
                let (_, short) = tile_status(ui, true, &mut checked, "Готов", TEXT, |ui| {
                    badge = ui.label("USB").rect;
                });
                assert!(short.rect.right() <= badge.left());
                assert!(short.rect.y_range().contains(badge.center().y));
            })
        });
    });
}
