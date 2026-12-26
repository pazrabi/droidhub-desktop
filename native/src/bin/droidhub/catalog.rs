use eframe::egui;
use serde_json::Value;

pub(super) const MAIN: [(&str, &str); 5] = [
    (
        "google_warmup",
        "Один сеанс в день на одном телефоне. Выберите аккаунт и срок.",
    ),
    (
        "full_diagnostics",
        "Разовая проверка подключения, экрана, батареи, памяти и сети.",
    ),
    (
        "account_warmup",
        "Разовый сеанс в браузере или приложении на одном телефоне.",
    ),
    (
        "package_check",
        "Проверить, установлено ли приложение на телефоне.",
    ),
    (
        "phone_geo_setup",
        "Изменить язык, часовой пояс и формат времени для выбранной страны.",
    ),
];

pub(super) fn title(scenario: &Value) -> &str {
    match scenario["id"].as_str() {
        Some("google_warmup") => "Прогрев Google",
        Some("google_region_check") => "Проверка региона Google",
        Some("account_warmup") => "Разовый прогрев аккаунта",
        Some("phone_geo_setup") => "Язык и время телефона",
        Some("phone_diagnostics") => "Диагностика без настройки заряда",
        Some("usb_diagnostics") => "Проверка подключения по USB",
        _ => scenario["title"].as_str().unwrap_or("Скрипт"),
    }
}

pub(super) fn description(scenario: &Value) -> &str {
    match scenario["id"].as_str() {
        Some("readiness") => "Проверить, запустился ли Android и достаточно ли заряда.",
        Some("usb_diagnostics") => "Проверить связь с телефоном по кабелю.",
        Some("phone_diagnostics") => "Разовая проверка состояния телефона без управления им.",
        Some("settings_check") => "Проверить, открываются ли настройки телефона.",
        Some("google_region_check") => {
            "Проверить регион аккаунта Google и при необходимости подать заявку на смену."
        }
        _ => MAIN
            .iter()
            .find(|(key, _)| scenario["id"] == *key)
            .map(|(_, text)| *text)
            .unwrap_or_else(|| title(scenario)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Card {
    Run(usize),
    Archive(&'static str),
}

pub(super) fn archived(id: &str) -> bool {
    !matches!(
        id,
        "full_diagnostics"
            | "phone_diagnostics"
            | "readiness"
            | "usb_diagnostics"
            | "package_check"
            | "settings_check"
            | "phone_geo_setup"
            | "google_warmup"
            | "google_region_check"
            | "account_warmup"
    )
}
pub(super) fn card(scenarios: &[Value], key: &'static str) -> Card {
    if archived(key) {
        Card::Archive(key)
    } else {
        Card::Run(
            scenarios
                .iter()
                .position(|s| s["id"] == key)
                .expect("catalog entry"),
        )
    }
}

fn paint_scenario_icon(ui: &mut egui::Ui, key: &str, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(28., 28.), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    p.rect_filled(rect, 6., crate::chrome::colors().control);
    p.rect_stroke(
        rect,
        6.,
        egui::Stroke::new(1_f32, crate::chrome::colors().line),
        egui::StrokeKind::Inside,
    );
    let c = rect.center();
    let s = egui::Stroke::new(1.35_f32, color);
    match key {
        "google_warmup" => {
            p.circle_stroke(c, 5.5, s);
            p.line_segment([c, c + egui::vec2(0., -3.2)], s);
            p.line_segment([c, c + egui::vec2(2.8, 1.4)], s);
        }
        "account_warmup" => {
            p.circle_stroke(c + egui::vec2(0., -2.6), 2.6, s);
            p.add(egui::Shape::line(
                (0..=10)
                    .map(|i| {
                        let a = std::f32::consts::PI * (1. + i as f32 / 10.);
                        c + egui::vec2(4.8 * a.cos(), 5.5 + 3.2 * a.sin())
                    })
                    .collect(),
                s,
            ));
        }
        "full_diagnostics" => {
            p.add(egui::Shape::line(
                vec![
                    c + egui::vec2(-6., 0.),
                    c + egui::vec2(-2.5, 0.),
                    c + egui::vec2(-1., -4.5),
                    c + egui::vec2(1.5, 4.5),
                    c + egui::vec2(3., 0.),
                    c + egui::vec2(6., 0.),
                ],
                s,
            ));
        }
        "package_check" => {
            p.rect_stroke(
                egui::Rect::from_center_size(c, egui::vec2(10.5, 10.5)),
                2.,
                s,
                egui::StrokeKind::Middle,
            );
            p.add(egui::Shape::line(
                vec![
                    c + egui::vec2(-2.6, 0.2),
                    c + egui::vec2(-0.5, 2.4),
                    c + egui::vec2(3.0, -2.0),
                ],
                s,
            ));
        }
        _ => {
            p.circle_stroke(c, 5.5, s);
            p.add(egui::Shape::ellipse_stroke(c, egui::vec2(2.3, 5.5), s));
            p.line_segment([c + egui::vec2(-5.5, 0.), c + egui::vec2(5.5, 0.)], s);
        }
    }
}

pub(super) fn show(
    ui: &mut egui::Ui,
    scenarios: &[Value],
    restore: Option<Card>,
    demo: bool,
) -> Option<Card> {
    ui.label(egui::RichText::new("Новый запуск").font(super::chrome::bold(ui, 19.)));
    ui.add_space(2.);
    ui.weak("Выберите скрипт. Перед запуском можно будет проверить телефоны и настройки.");
    ui.add_space(10.);
    let mut opened = None;
    let mut focus = None;
    let mut ids = Vec::new();

    for (pos, (key, description)) in MAIN.into_iter().enumerate() {
        if pos == 2 {
            ui.add_space(12.);
            ui.label(
                egui::RichText::new("Другие скрипты")
                    .font(super::chrome::bold(ui, 13.5))
                    .color(crate::chrome::colors().muted),
            );
            ui.add_space(4.);
        } else if pos > 0 {
            ui.add_space(6.);
        }
        let index = card(scenarios, key);
        let (name, label) = match index {
            Card::Run(i) => (title(&scenarios[i]), "Выбрать"),
            Card::Archive(id) if demo => (super::history::scenario_title(id), "Открыть демо"),
            Card::Archive(id) => (super::history::scenario_title(id), "Открыть архив"),
        };
        let row = super::chrome::surface()
            .inner_margin(egui::Margin::symmetric(14, 11))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let featured = pos < 2;
                let button = if featured {
                    super::chrome::primary(label)
                } else {
                    egui::Button::new(label)
                }
                .min_size(egui::vec2(104., 30.));
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 42.),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        let button = ui.add(button);
                        ui.add_space(12.);
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            paint_scenario_icon(
                                ui,
                                key,
                                if featured {
                                    crate::chrome::colors().text
                                } else {
                                    crate::chrome::colors().muted
                                },
                            );
                            ui.add_space(4.);
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 3.;
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(name)
                                            .font(super::chrome::bold(ui, 14.5)),
                                    )
                                    .wrap()
                                    .selectable(false),
                                );
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(description)
                                            .size(13.)
                                            .color(crate::chrome::colors().muted),
                                    )
                                    .wrap()
                                    .selectable(false),
                                );
                            });
                        });
                        button
                    },
                )
                .inner
            });
        let click = row
            .response
            .interact(egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let button = row.inner;
        if restore == Some(index) {
            button.request_focus();
            button.scroll_to_me(None);
            button.ctx.request_repaint();
        }
        if button.has_focus() {
            button.ctx.memory_mut(|m| {
                m.set_focus_lock_filter(
                    button.id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        horizontal_arrows: true,
                        ..Default::default()
                    },
                )
            });
            focus = Some(ids.len());
        }
        ids.push(button.id);
        if button.clicked() || click.clicked() {
            opened = Some(index);
        }
    }
    if let Some(i) = focus {
        use egui::Key::*;
        let next = ui.input_mut(|input| {
            [ArrowDown, ArrowRight, ArrowUp, ArrowLeft, Home, End]
                .into_iter()
                .find(|key| input.consume_key(egui::Modifiers::NONE, *key))
                .map(|key| match key {
                    Home => 0,
                    End => ids.len() - 1,
                    ArrowUp | ArrowLeft => (i + ids.len() - 1) % ids.len(),
                    _ => (i + 1) % ids.len(),
                })
        });
        if let Some(n) = next {
            ui.memory_mut(|m| m.request_focus(ids[n]));
            ui.ctx().request_repaint();
        }
    }
    ui.add_space(8.);
    super::chrome::surface()
        .inner_margin(egui::Margin::symmetric(14, 11))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.collapsing("Другие проверки", |ui| {
                ui.add_space(4.);
                ui.horizontal_wrapped(|ui| {
                    for (i, s) in scenarios
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| !MAIN.iter().any(|(key, _)| s["id"] == *key))
                    {
                        if ui.button(title(s)).clicked() {
                            opened = Some(Card::Run(i));
                        }
                    }
                });
            });
        });
    opened
}

#[test]
fn catalog_return_restores_card_and_arrow_keys_wrap() {
    let ctx = egui::Context::default();
    let scenarios = serde_json::from_str::<Value>(include_str!("../../../scenarios.json")).unwrap();
    let scenarios = scenarios["scenarios"].as_array().unwrap();
    let index = |id| card(scenarios, id);
    let draw = |restore: Option<Card>, key: Option<egui::Key>| {
        let mut input = egui::RawInput::default();
        if let Some(key) = key {
            input.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            });
        }
        let mut opened = None;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                opened = opened.or(show(ui, scenarios, restore, false));
            });
        });
        opened
    };
    let last = index("phone_geo_setup");
    draw(Some(last), None);
    draw(None, None);
    assert_eq!(draw(None, Some(egui::Key::Enter)), Some(last));
    draw(Some(last), None);
    draw(None, None);
    draw(None, Some(egui::Key::ArrowRight));
    draw(None, None);
    assert_eq!(
        draw(None, Some(egui::Key::Enter)),
        Some(index("google_warmup"))
    );

    assert!(scenarios.iter().any(|s| s["id"] == "google_warmup"));
    draw(Some(index("google_warmup")), None);
    draw(None, None);
    let google_pos = scenarios
        .iter()
        .position(|s| s["id"] == "google_warmup")
        .unwrap();
    assert_eq!(
        draw(None, Some(egui::Key::Enter)),
        Some(Card::Run(google_pos))
    );

    let id = "account_warmup";
    assert!(scenarios.iter().any(|s| s["id"] == id));
    assert!(MAIN.iter().any(|(key, _)| *key == id));
    let account_pos = scenarios.iter().position(|s| s["id"] == id).unwrap();
    draw(Some(index(id)), None);
    draw(None, None);
    assert_eq!(
        draw(None, Some(egui::Key::Enter)),
        Some(Card::Run(account_pos))
    );
}

#[test]
fn catalog_buttons_align_on_the_right_edge() {
    let ctx = egui::Context::default();
    let scenarios = serde_json::from_str::<Value>(include_str!("../../../scenarios.json")).unwrap();
    let scenarios = scenarios["scenarios"].as_array().unwrap();
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(960., 700.),
        )),
        ..Default::default()
    };
    let output = ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = show(ui, scenarios, None, false);
        });
    });
    let mut rights = Vec::new();
    let mut widths = Vec::new();
    for shape in &output.shapes {
        if let egui::epaint::Shape::Text(text) = &shape.shape {
            if text.galley.text() == "Выбрать" {
                let rect = text.galley.rect.translate(text.pos.to_vec2());
                rights.push(rect.right());
                widths.push(rect.width());
            }
        }
    }
    assert_eq!(rights.len(), MAIN.len());
    let first_right = rights[0];
    assert!(
        rights.iter().all(|r| (*r - first_right).abs() < 1.0),
        "buttons should align vertically: {rights:?}"
    );
    assert!(
        first_right > 800.,
        "buttons should be anchored near the right edge, got {first_right}"
    );
}
