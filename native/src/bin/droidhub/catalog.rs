use eframe::egui;
use serde_json::Value;

pub(super) const MAIN: [(&str,&str);5] = [
("google_warmup","Многодневный прогрев Google-аккаунта с автоматическим дневным графиком, 2FA, контролем IP, активного аккаунта и алертами в Telegram."),
("account_warmup","Прогрев выбранного аккаунта на одном USB-телефоне с привязкой к записи из Хранилища."),
("full_diagnostics","USB, Android, экран, батарея, память, хранилище, сеть и проба управления."),
("package_check","Проверяет по имени пакета, установлено ли нужное приложение в основном профиле Android."),
("phone_geo_setup","Автоматически настраивает часовой пояс, локаль и формат времени телефона под выбранное гео."),
];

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
    let (rect, _) = ui.allocate_exact_size(egui::vec2(26., 26.), egui::Sense::hover());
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
    ui.add_space(2.);
    ui.label(egui::RichText::new("Каталог сценариев").font(super::chrome::bold(ui, 19.)));
    ui.add_space(2.);
    ui.weak("Выберите сценарий для настройки устройств и параметров запуска.");
    ui.add_space(12.);
    ui.spacing_mut().item_spacing = egui::vec2(12., 10.);
    let avail = ui.available_width();
    let mut opened = None;
    let mut focus = None;
    let mut ids = Vec::new();

    let sections: [(&str, &[(&str, &str)], usize, f32); 2] = [
        (
            "Прогрев и аккаунты",
            &MAIN[0..2],
            if avail >= 600. { 2 } else { 1 },
            58.,
        ),
        (
            "Диагностика и система",
            &MAIN[2..5],
            if avail >= 760. {
                3
            } else if avail >= 520. {
                2
            } else {
                1
            },
            56.,
        ),
    ];

    for (sec_idx, (heading, entries, columns, desc_h)) in sections.into_iter().enumerate() {
        if sec_idx > 0 {
            ui.add_space(6.);
        }
        ui.label(
            egui::RichText::new(heading)
                .font(super::chrome::bold(ui, 12.5))
                .color(crate::chrome::colors().muted),
        );
        for row in entries.chunks(columns) {
            ui.columns(columns, |cols| {
                for (col, (key, description)) in cols.iter_mut().zip(row) {
                    let index = card(scenarios, key);
                    let (title, label) = match index {
                        Card::Run(i) => (scenarios[i]["title"].as_str().unwrap(), "Настроить"),
                        Card::Archive(id) if demo => {
                            (super::history::scenario_title(id), "Открыть демо")
                        }
                        Card::Archive(id) => (super::history::scenario_title(id), "Открыть архив"),
                    };
                    let (tag, scope) = match (key, index) {
                        (_, Card::Archive(_)) => ("Архив", "Только просмотр"),
                        (&"full_diagnostics", Card::Run(i)) => {
                            let max = scenarios[i]["max_targets"].as_u64().unwrap_or(20);
                            (
                                "Диагностика",
                                if max > 1 {
                                    "До 20 устройств"
                                } else {
                                    "1 устройство"
                                },
                            )
                        }
                        (&"package_check", _) => ("Проверка", "До 20 устройств"),
                        (&"account_warmup", _) => ("Прогрев", "1 телефон · Хранилище"),
                        (&"google_warmup", _) => ("Многодневный", "1 телефон · Автоплан"),
                        (&"phone_geo_setup", _) => ("Система", "Гео, время и язык"),
                        _ => ("Сценарий", "Устройства USB"),
                    };
                    let description = match index {
                        Card::Archive(_) if demo => {
                            "Демо · выбор площадки, циклы и отчёт на вымышленных данных."
                        }
                        _ => *description,
                    };
                    let featured = sec_idx == 0;
                    let card_out = super::chrome::surface()
                        .inner_margin(if columns >= 3 {
                            egui::Margin::symmetric(14, 13)
                        } else {
                            egui::Margin::symmetric(16, 14)
                        })
                        .show(col, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 8.;
                            ui.spacing_mut().interact_size.y = 28.;
                            ui.horizontal(|ui| {
                                paint_scenario_icon(
                                    ui,
                                    key,
                                    if featured {
                                        crate::chrome::colors().text
                                    } else {
                                        crate::chrome::colors().muted
                                    },
                                );
                                ui.add_space(2.);
                                super::chrome::trailing(ui, |ui| {
                                    super::chrome::pill(
                                        ui,
                                        tag,
                                        crate::chrome::colors().muted,
                                        crate::chrome::colors().control,
                                        crate::chrome::colors().line,
                                    );
                                    ui.add_space(4.);
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(egui::RichText::new(title).font(
                                                    super::chrome::bold(
                                                        ui,
                                                        if columns >= 3 { 14. } else { 15. },
                                                    ),
                                                ))
                                                .truncate()
                                                .selectable(false),
                                            );
                                        },
                                    );
                                });
                            });
                            ui.allocate_ui_with_layout(
                                egui::vec2(ui.available_width(), desc_h),
                                egui::Layout::left_to_right(egui::Align::Min),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(description)
                                                .size(13.)
                                                .color(crate::chrome::colors().muted),
                                        )
                                        .wrap(),
                                    );
                                },
                            );
                            ui.separator();
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(scope)
                                        .size(12.)
                                        .color(crate::chrome::colors().muted),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let btn = if featured {
                                            crate::chrome::primary(
                                                egui::RichText::new(label).size(13.),
                                            )
                                            .min_size(egui::vec2(96., 28.))
                                        } else {
                                            egui::Button::new(egui::RichText::new(label).size(13.))
                                                .min_size(egui::vec2(92., 28.))
                                        };
                                        ui.add(btn)
                                    },
                                )
                                .inner
                            })
                            .inner
                        });
                    let click = card_out
                        .response
                        .interact(egui::Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if click.hovered() || card_out.inner.hovered() {
                        col.painter().rect_stroke(
                            card_out.response.rect,
                            10.,
                            egui::Stroke::new(1_f32, crate::chrome::colors().muted),
                            egui::StrokeKind::Inside,
                        );
                    }
                    let button = card_out.inner;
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
            });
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
    ui.add_space(6.);
    super::chrome::surface().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.collapsing(
            "Дополнительные проверки и диагностика",
            |ui| {
                ui.add_space(4.);
                ui.horizontal_wrapped(|ui| {
                    for (i, s) in scenarios
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| !MAIN.iter().any(|(key, _)| s["id"] == *key))
                    {
                        if ui.button(s["title"].as_str().unwrap()).clicked() {
                            opened = Some(Card::Run(i));
                        }
                    }
                });
            },
        );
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
