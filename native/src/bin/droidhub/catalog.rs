use eframe::egui;
use serde_json::Value;

/// Первичные режимы панели управления скриптами.
/// Все сценарии подключаются к одному из этих трёх режимов, а не наоборот.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ScenarioKind {
    /// Непрерывная работа (например, 7 дней подряд) с живой историей действий в панели.
    Continuous,
    /// Фоновые/ежедневные планы с расписанием, паузой и управлением по дням.
    Scheduled,
    /// Разовые задачи до положительного или отрицательного результата.
    OneShot,
}

impl ScenarioKind {
    pub(super) fn for_scenario(id: &str) -> Self {
        match id {
            "google_warmup" | "account_warmup" => Self::Continuous,
            _ => Self::OneShot,
        }
    }

    pub(super) fn badge(self) -> &'static str {
        match self {
            Self::Continuous => "Постоянный",
            Self::Scheduled => "Фоновый",
            Self::OneShot => "Разовый",
        }
    }

    pub(super) fn section_title(self) -> &'static str {
        match self {
            Self::Continuous => "Постоянные",
            Self::Scheduled => "Фоновые",
            Self::OneShot => "Разовые",
        }
    }

    pub(super) fn section_subtitle(self) -> &'static str {
        match self {
            Self::Continuous => "Непрерывная работа с историей действий.",
            Self::Scheduled => "Ежедневные сеансы с расписанием и паузой.",
            Self::OneShot => "Один запуск до получения результата.",
        }
    }

    pub(super) fn pill_colors(self) -> (egui::Color32, egui::Color32, egui::Color32) {
        let c = crate::chrome::colors();
        match self {
            Self::Continuous => (c.text, c.selected, c.line),
            Self::Scheduled => (c.good, c.control, c.line),
            Self::OneShot => (c.muted, c.inset, c.line),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ModeFilter {
    #[default]
    All,
    Continuous,
    Scheduled,
    OneShot,
}

impl ModeFilter {
    pub(super) fn matches(self, kind: ScenarioKind) -> bool {
        match self {
            Self::All => true,
            Self::Continuous => kind == ScenarioKind::Continuous,
            Self::Scheduled => kind == ScenarioKind::Scheduled,
            Self::OneShot => kind == ScenarioKind::OneShot,
        }
    }

    pub(super) fn picker(ui: &mut egui::Ui, current: &mut Self) {
        let options = [
            (Self::All, "Все режимы"),
            (Self::Scheduled, ScenarioKind::Scheduled.section_title()),
            (Self::Continuous, ScenarioKind::Continuous.section_title()),
            (Self::OneShot, ScenarioKind::OneShot.section_title()),
        ];
        let name = options
            .iter()
            .find(|(value, _)| value == current)
            .unwrap()
            .1;
        let trigger = super::scripts::cards::tool(
            ui,
            super::scripts::cards::Icon::Filter,
            name,
            "Отфильтровать по режиму",
            *current != Self::All,
            false,
        );
        egui::Popup::menu(&trigger).show(|ui| {
            ui.set_min_width(166.);
            ui.spacing_mut().interact_size.y = 29.;
            for (value, label) in options {
                let r = ui.selectable_value(current, value, label);
                if r.clicked() {
                    ui.close();
                }
                let description = match value {
                    Self::All => "Показать все режимы",
                    Self::Scheduled => ScenarioKind::Scheduled.section_subtitle(),
                    Self::Continuous => ScenarioKind::Continuous.section_subtitle(),
                    Self::OneShot => ScenarioKind::OneShot.section_subtitle(),
                };
                r.on_hover_text(description);
            }
        });
    }
}

pub(super) const MAIN: [(&str, &str); 3] = [
    (
        "google_warmup",
        "Автономный постоянный прогрев 24/7 на 7–30 дней: волны, сон по гео, контроль региона и управление из Telegram.",
    ),
    (
        "account_warmup",
        "Длительный непрерывный сеанс активности в браузере или приложении с историей действий в панели.",
    ),
    (
        "full_diagnostics",
        "Единая диагностика: USB, ОС, батарея, память, диск, экран, блокировка, сеть, окружение, приложения и очередь ввода.",
    ),
];

pub(super) fn title(scenario: &Value) -> &str {
    match scenario["id"].as_str() {
        Some("google_warmup") => "Прогрев Google",
        Some("google_region_check") => "Проверка региона Google",
        Some("account_warmup") => "Прогрев аккаунта",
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
        Some("phone_geo_setup") => {
            "Изменить язык, часовой пояс и формат времени Android под выбранную страну."
        }
        Some("package_check") => "Быстро проверить, установлено ли нужное приложение на телефоне.",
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

fn paint_scenario_icon(ui: &egui::Ui, rect: egui::Rect, key: &str, color: egui::Color32) {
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
        "google_region_check" => {
            p.circle_stroke(c + egui::vec2(0., -1.8), 3.6, s);
            p.add(egui::Shape::line(
                vec![
                    c + egui::vec2(-3.1, 0.4),
                    c + egui::vec2(0., 6.0),
                    c + egui::vec2(3.1, 0.4),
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

fn short_description(key: &str) -> &'static str {
    match key {
        "google_warmup" => "Постоянный 24/7 прогрев с контролем региона.",
        "account_warmup" => "Циклы в браузере или приложении.",
        "full_diagnostics" => "USB, экран, батарея, диск, RAM, сеть, окружение и приложения.",
        "google_region_check" => "Сверка страны аккаунта с выбранной.",
        "phone_geo_setup" => "Язык и часовой пояс Android.",
        "package_check" => "Установлен ли нужный пакет Android.",
        "readiness" => "Загрузка Android и уровень заряда.",
        "usb_diagnostics" => "Связь с телефоном по кабелю.",
        "phone_diagnostics" => "Проверка без управления телефоном.",
        "settings_check" => "Открытие настроек Android.",
        _ => "Открыть параметры запуска.",
    }
}

pub(super) fn show(
    ui: &mut egui::Ui,
    scenarios: &[Value],
    restore: Option<Card>,
    demo: bool,
    filter: &mut ModeFilter,
    search: &mut String,
) -> Option<Card> {
    use super::{
        chrome,
        scripts::{
            cards::{icon, line, Icon},
            Status,
        },
    };
    use egui::{pos2, vec2, FontId, Rect, Stroke, StrokeKind};
    let compact = ui.ctx().screen_rect().height() < 630.;
    let c = chrome::colors();
    let w = ui.available_width();
    let search_id = ui.id().with("find-script");
    let mut activate_first = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().interact_size.y = 30.;
        let search_box = ui.add(
            egui::TextEdit::singleline(search)
                .id(search_id)
                .hint_text("Найти скрипт")
                .margin(egui::Margin::symmetric(10, 7))
                .desired_width((w - 270.).clamp(140., 440.)),
        );
        if search_box.lost_focus() {
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                search.clear();
            }
            activate_first = ui.input(|i| i.key_pressed(egui::Key::Enter));
        }
        if !search.is_empty() && ui.button("Сбросить").clicked() {
            search.clear();
        }
        chrome::trailing(ui, |ui| {
            ModeFilter::picker(ui, filter);
        });
    });
    let needle = search.trim().to_lowercase().replace('ё', "е");
    let accepts = |s: &Value| {
        let id = s["id"].as_str().unwrap_or_default();
        let kind = ScenarioKind::for_scenario(id);
        filter.matches(kind)
            && (needle.is_empty()
                || [
                    title(s),
                    description(s),
                    id,
                    kind.section_title(),
                    short_description(id),
                ]
                .iter()
                .any(|text| text.to_lowercase().replace('ё', "е").contains(&needle)))
    };
    let mut items: Vec<_> = MAIN
        .into_iter()
        .filter_map(|(id, _)| {
            let index = card(scenarios, id);
            match index {
                Card::Run(n) if !accepts(&scenarios[n]) => None,
                _ => Some((id, index)),
            }
        })
        .collect();
    let extra: Vec<_> = scenarios
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let id = s["id"].as_str()?;
            // Duplicate legacy diagnostic cards are merged into `full_diagnostics`.
            if matches!(
                id,
                "readiness" | "usb_diagnostics" | "phone_diagnostics" | "settings_check"
            ) {
                return None;
            }
            (!MAIN.iter().any(|(key, _)| *key == id) && accepts(s)).then_some((id, Card::Run(i)))
        })
        .collect();
    let id = ui.id().with("extra-scenarios");
    let mut expanded = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let filtering = !needle.is_empty() || *filter != ModeFilter::All;
    if filtering || expanded {
        items.extend(extra.iter().copied());
    }
    ui.add_space(if compact { 6. } else { 10. });
    let columns = if w >= 650. { 2 } else { 1 };
    let gap = if compact { 9. } else { 12. };
    let width = (w - (columns - 1) as f32 * gap) / columns as f32;
    let height = if compact { 75. } else { 94. };
    let mut opened = items
        .first()
        .filter(|_| activate_first)
        .map(|(_, card)| *card);
    let mut ids = Vec::new();
    let mut focus = None;
    for (row, chunk) in items.chunks(columns).enumerate() {
        if row > 0 {
            ui.add_space(gap - ui.spacing().item_spacing.y);
        }
        let (_, band) = ui.allocate_space(vec2(w, height));
        for (i, &(key, index)) in chunk.iter().enumerate() {
            let rect = Rect::from_min_size(
                band.min + vec2(i as f32 * (width + gap), 0.),
                vec2(width, height),
            );
            let (name, hint) = match index {
                Card::Run(n) => (title(&scenarios[n]), description(&scenarios[n])),
                Card::Archive(s) => (
                    super::history::scenario_title(s),
                    if demo {
                        "Открыть демо"
                    } else {
                        "Открыть архив"
                    },
                ),
            };
            let kind = ScenarioKind::for_scenario(key);
            let resp = ui
                .interact(rect, ui.id().with(("scenario", key)), egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(format!("{name} · {}\n{hint}", kind.badge()));
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, resp.enabled(), name)
            });
            if restore == Some(index) {
                resp.request_focus();
                resp.scroll_to_me(None);
            }
            if resp.has_focus() {
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        resp.id,
                        egui::EventFilter {
                            vertical_arrows: true,
                            horizontal_arrows: true,
                            ..Default::default()
                        },
                    )
                });
                focus = Some(ids.len());
            }
            if resp.clicked() {
                opened = Some(index);
            }
            ids.push(resp.id);
            let active = resp.hovered() || resp.has_focus();
            let p = ui.painter();
            p.rect_filled(rect, 12, if active { c.control } else { c.surface });
            p.rect_stroke(
                rect,
                12,
                Stroke::new(1_f32, if active { c.muted } else { c.line }),
                StrokeKind::Inside,
            );
            let color = match kind {
                ScenarioKind::Scheduled => Status::Waiting.color(ui),
                ScenarioKind::Continuous => Status::Running.color(ui),
                ScenarioKind::OneShot => c.muted,
            };
            let (x, y) = (rect.left() + 15., rect.center().y);
            paint_scenario_icon(
                ui,
                Rect::from_center_size(pos2(x + 15., y), vec2(34., 34.)),
                key,
                color,
            );
            let left = x + 44.;
            let block = |dy| {
                Rect::from_center_size(
                    pos2((left + rect.right() - 33.) / 2., y + dy),
                    vec2(width - 92., 21.),
                )
            };
            line(
                ui,
                block(-11.),
                name,
                chrome::bold(ui, if width < 380. { 14. } else { 15. }),
                c.text,
            );
            line(
                ui,
                block(11.),
                short_description(key),
                FontId::proportional(12.5),
                c.muted,
            );
            icon(ui, pos2(rect.right() - 18., y), Icon::Arrow, c.muted);
        }
    }
    if let Some(i) = focus {
        use egui::Key::*;
        let n = ids.len();
        let next = ui.input_mut(|input| {
            [ArrowDown, ArrowRight, ArrowUp, ArrowLeft, Home, End]
                .into_iter()
                .find(|key| input.consume_key(egui::Modifiers::NONE, *key))
                .map(|key| match key {
                    Home => 0,
                    End => n - 1,
                    ArrowUp => (i + n - columns.min(n)) % n,
                    ArrowDown => (i + columns) % n,
                    ArrowLeft => (i + n - 1) % n,
                    _ => (i + 1) % n,
                })
        });
        if let Some(next) = next {
            ui.memory_mut(|m| m.request_focus(ids[next]));
            if let Some(r) = ui.ctx().read_response(ids[next]) {
                r.scroll_to_me(None);
            }
            ui.ctx().request_repaint();
        }
    }
    if items.is_empty() {
        ui.weak("По этим условиям скриптов нет.");
        if ui.button("Показать все скрипты").clicked() {
            search.clear();
            *filter = ModeFilter::All;
        }
    }
    if !filtering && !extra.is_empty() {
        ui.add_space(6.);
        let label = if expanded {
            "Скрыть дополнительные сценарии".into()
        } else {
            format!("+  Дополнительные сценарии ({})", extra.len())
        };
        if ui.add(egui::Button::new(label).frame(false)).clicked() {
            expanded = !expanded;
            ui.data_mut(|d| d.insert_temp(id, expanded));
        }
    }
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
        let mut filter = ModeFilter::All;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                opened = opened.or(show(
                    ui,
                    scenarios,
                    restore,
                    false,
                    &mut filter,
                    &mut String::new(),
                ));
            });
        });
        opened
    };
    let last = index("full_diagnostics");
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
fn catalog_search_includes_hidden_checks_and_enter_only_opens_matches() {
    let ctx = egui::Context::default();
    let data = serde_json::from_str::<Value>(include_str!("../../../scenarios.json")).unwrap();
    let scenarios = data["scenarios"].as_array().unwrap();
    for (query, expected) in [
        ("  ReAdInEsS ", None),
        ("usb_diagnostics", None),
        ("phone_diagnostics", None),
        ("settings_check", None),
        ("package_check", Some(card(scenarios, "package_check"))),
        ("phone_geo_setup", Some(card(scenarios, "phone_geo_setup"))),
        (
            "google_region_check",
            Some(card(scenarios, "google_region_check")),
        ),
        (
            "full_diagnostics",
            Some(card(scenarios, "full_diagnostics")),
        ),
        ("несуществующий сценарий", None),
    ] {
        let mut query = query.to_string();
        let mut opened = None;
        for enter in [false, true] {
            let mut input = egui::RawInput::default();
            if enter {
                input.events.push(egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                });
            }
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    if !enter {
                        let id = ui.id().with("find-script");
                        ui.memory_mut(|m| m.request_focus(id));
                    }
                    opened = opened.or(show(
                        ui,
                        scenarios,
                        None,
                        false,
                        &mut ModeFilter::All,
                        &mut query,
                    ));
                });
            });
            if !enter {
                assert!(opened.is_none());
            }
        }
        assert_eq!(opened, expected);
    }
}

#[test]
fn first_launch_lists_all_core_scenarios_in_bounds() {
    let source = serde_json::from_str::<Value>(include_str!("../../../scenarios.json")).unwrap();
    let scenarios = source["scenarios"].as_array().unwrap();
    for width in [340., 710., 740., 1020., 1260.] {
        let ctx = egui::Context::default();
        super::chrome::theme(&ctx);
        let mut filter = ModeFilter::All;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 800.),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    show(ui, scenarios, None, false, &mut filter, &mut String::new());
                });
            },
        );
        let mut cards = Vec::new();
        for shape in &output.shapes {
            let egui::Shape::Text(text) = &shape.shape else {
                continue;
            };
            let rect = text.galley.rect.translate(text.pos.to_vec2());
            assert!(
                rect.left() >= 0. && rect.right() <= width + 1.,
                "{width}: {} at {rect:?}",
                text.galley.text()
            );
            if MAIN
                .iter()
                .any(|(key, _)| text.galley.text() == short_description(key))
            {
                assert_eq!(text.galley.rows.len(), 1);
                cards.push(rect);
            }
        }
        assert_eq!(cards.len(), MAIN.len(), "{width}: {cards:?}");
        if width >= 710. {
            assert!(cards
                .chunks_exact(2)
                .all(|pair| pair[0].right() < pair[1].left()
                    && (pair[0].top() - pair[1].top()).abs() < 1.));
        }
    }
}
