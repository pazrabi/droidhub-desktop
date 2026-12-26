//! In-memory example for --demo. No journal, device, scheduling or vault access.
use super::{cards, chrome, Action, Key, Progress, ScenarioKind, Status, Target, Task};
use crate::warmup_plans_ui::{render_step_timeline, StepEvent};
use eframe::egui::{self, pos2, vec2, Align2, Color32 as C, FontId, Rect, Stroke};

#[derive(Default)]
pub(super) struct Example {
    pause: bool,
    day_finished: bool,
    connected: bool,
    cycles: u32,
    later: bool,
    checked: bool,
}

pub(super) fn model(index: usize) -> &'static str {
    match index {
        0 | 4 => "Pixel 8",
        1 => "Galaxy S23",
        2 => "Pixel 7a",
        _ => "Redmi Note 12",
    }
}

impl Example {
    pub(super) fn tasks(&self) -> Vec<Task> {
        let row =
            |i: usize, name: &str, title: &str, stage: &str, status, kind, progress, primary| {
                Task {
                    target: Target {
                        key: Key::Demo(i),
                        serial: format!("demo-{}", if i == 4 { 0 } else { i }),
                    },
                    name: name.into(),
                    title: title.into(),
                    stage: stage.into(),
                    note: match i {
                        1 if !self.connected => "Ждёт подключения с 10:30",
                        1 => "Телефон снова на связи",
                        2 => "Сеанс в браузере",
                        3 => "Ежедневный план",
                        4 => "Разовая проверка",
                        _ => "Прогрев по расписанию",
                    }
                    .into(),
                    status,
                    kind,
                    progress,
                    primary,
                    report: None,
                }
            };
        use ScenarioKind::*;
        let black = match (self.day_finished, self.pause) {
            (true, true) => (Status::Paused, "Автозапуск выключен"),
            (true, false) => (Status::Waiting, "Завтра после 10:35"),
            (false, true) => (Status::PauseAfter, "День 9 · Просмотр карты"),
            _ => (Status::Running, "День 9 · Просмотр карты"),
        };
        let cycles = self.cycles + 3;
        let mut tasks = vec![
            row(
                0,
                "Чёрный",
                "Прогрев Google  ·  DE",
                black.1,
                black.0,
                Continuous,
                Progress::Count(8 + u32::from(self.day_finished), 30, "дней"),
                if self.day_finished {
                    Action::Open
                } else {
                    Action::Observe
                },
            ),
            row(
                1,
                "Белый",
                "Прогрев Google  ·  GB",
                if self.connected {
                    "День 7 · Проверка телефона"
                } else {
                    "Подключите кабель"
                },
                if self.connected {
                    Status::Running
                } else {
                    Status::Usb
                },
                Continuous,
                Progress::Count(6, 15, "дней"),
                if self.connected {
                    Action::Observe
                } else {
                    Action::Usb
                },
            ),
            row(
                2,
                "Синий",
                "Прогрев аккаунта",
                if cycles == 8 {
                    "Все циклы выполнены".to_owned()
                } else {
                    format!("Цикл {} · Чтение статьи", cycles + 1)
                }
                .as_str(),
                if cycles == 8 {
                    Status::Done
                } else {
                    Status::Running
                },
                Scheduled,
                Progress::Count(cycles, 8, "циклов"),
                if cycles == 8 {
                    Action::Open
                } else {
                    Action::Observe
                },
            ),
            row(
                3,
                "Мята",
                "Прогрев Google  ·  US",
                if self.later {
                    "После 18:00"
                } else {
                    "После 11:10"
                },
                Status::Waiting,
                Scheduled,
                Progress::Count(4, 7, "дней"),
                Action::Edit,
            ),
        ];
        tasks.push(row(
            4,
            "Чёрный",
            "Диагностика телефона",
            if self.checked {
                "Проверки завершены"
            } else if self.day_finished {
                "Проверка экрана"
            } else {
                "После прогрева Google"
            },
            if self.checked {
                Status::Done
            } else if self.day_finished {
                Status::Running
            } else {
                Status::Queued
            },
            OneShot,
            Progress::Text(
                if self.checked {
                    "Экран и питание в норме"
                } else if self.day_finished {
                    "Сбор данных"
                } else {
                    "Ждёт 3 мин"
                }
                .into(),
            ),
            Action::Open,
        ));
        tasks
    }

    fn actions(&self, index: usize) -> Vec<StepEvent> {
        let day = chrono::Local::now().date_naive();
        let event = |minute, title: &str, active| StepEvent {
            step_id: Some(title.into()),
            status: if active { "running" } else { "succeeded" }.into(),
            code: None,
            created_at: day
                .and_hms_opt(10, minute, 0)
                .and_then(|at| at.and_local_timezone(chrono::Local).earliest())
                .map_or(0, |time| time.timestamp()),
        };
        match index {
            0 => vec![
                event(36, "transport", false),
                event(37, "app_launch", false),
                event(39, "region_check", false),
                event(40, "Просмотр карты", !self.day_finished),
            ],
            1 if self.connected => vec![
                event(41, "transport", false),
                event(42, "Проверка телефона", true),
            ],
            2 => vec![
                event(36, "Запуск браузера", false),
                event(38, "Переход к статье", false),
                event(41, "Чтение статьи", self.cycles < 5),
            ],
            4 if self.day_finished => vec![
                event(42, "battery", false),
                event(43, "Проверка экрана", !self.checked),
            ],
            _ => Vec::new(),
        }
    }

    pub(super) fn detail(&mut self, ui: &mut egui::Ui, index: usize) {
        match index {
            0 => {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(if self.pause {
                            "Снять паузу"
                        } else if self.day_finished {
                            "Пауза"
                        } else {
                            "Пауза после сеанса"
                        })
                        .clicked()
                    {
                        self.pause = !self.pause;
                    }
                    if !self.day_finished
                        && ui.add(chrome::primary("Завершить день в демо")).clicked()
                    {
                        self.day_finished = true;
                    }
                });
            }
            1 if !self.connected => {
                ui.label("Проверьте кабель и разрешите отладку по USB на телефоне.");
                if ui.add(chrome::primary("Вернуть USB в демо")).clicked() {
                    self.connected = true;
                }
            }
            2 if self.cycles < 5 => {
                if ui.button("Следующий цикл").clicked() {
                    self.cycles += 1;
                }
            }
            3 => {
                ui.horizontal(|ui| {
                    ui.label("Ежедневно после");
                    ui.selectable_value(&mut self.later, false, "11:10");
                    ui.selectable_value(&mut self.later, true, "18:00");
                });
            }
            4 if self.day_finished && !self.checked => {
                if ui.button("Завершить проверку").clicked() {
                    self.checked = true;
                }
            }
            _ => {}
        }
        let actions = self.actions(index);
        if !actions.is_empty() {
            ui.add_space(7.);
            ui.label(egui::RichText::new(super::ACTION_HISTORY).font(chrome::bold(ui, 14.)));
            render_step_timeline(ui, &actions, ("demo-actions", index), 155.);
        }
        ui.add_space(14.);
        ui.weak("Изменения в демо не затрагивают телефоны и планы.");
    }
}

pub(super) fn screen(ui: &egui::Ui, rect: Rect, index: usize, status: Status, radius: f32) {
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let at = |x: f32, y: f32| {
        pos2(
            rect.left() + rect.width() * x,
            rect.top() + rect.height() * y,
        )
    };
    let r = |x, y, w: f32, h: f32| {
        Rect::from_min_size(at(x, y), vec2(w * rect.width(), h * rect.height()))
    };
    let scale = rect.width() / 90.;
    let white = C::WHITE;
    let black = C::from_rgb(27, 30, 38);
    let text = |x, y, size: f32, s: &str, c| {
        p.text(
            at(x, y),
            Align2::CENTER_CENTER,
            s,
            FontId::proportional(size * scale),
            c,
        );
    };
    let path = |pts: &[(f32, f32)], width: f32, color| {
        p.add(egui::Shape::line(
            pts.iter().map(|(x, y)| at(*x, *y)).collect(),
            Stroke::new(width * scale, color),
        ));
    };
    let green = C::from_rgb(174, 217, 180);
    let blue = C::from_rgb(64, 127, 241);
    match (index, status) {
        (_, Status::Usb) => {
            p.rect_filled(rect, radius, C::from_gray(25));
            let fg = C::from_rgb(245, 179, 93);
            for (s, alpha) in [(0.23, 0.12), (0.18, 0.17)] {
                p.circle_stroke(
                    at(0.5, 0.46),
                    rect.width() * s,
                    Stroke::new(1_f32, fg.gamma_multiply(alpha)),
                );
            }
            cards::icon(ui, at(0.5, 0.46), cards::Icon::Usb, fg);
            text(0.5, 0.65, 7., "Нет USB", white);
        }
        (0, Status::Running | Status::PauseAfter) | (4, Status::Queued) => {
            p.rect_filled(rect, radius, C::from_rgb(235, 234, 225));
            for (x, y, w, h) in [
                (0.02, 0.26, 0.23, 0.14),
                (0.7, 0.6, 0.28, 0.23),
                (0.02, 0.71, 0.21, 0.1),
            ] {
                p.rect_filled(r(x, y, w, h), 3., green);
            }
            for i in -1..11 {
                let b = i as f32 * 0.095;
                if i > 0 && i < 9 {
                    path(&[(0., b + 0.18), (1., b - 0.05)], 2., white);
                }
                path(&[(b, 0.08), (b + 0.62, 0.86)], 1.8, white);
            }
            path(
                &[
                    (0., 0.61),
                    (0.29, 0.62),
                    (0.48, 0.58),
                    (0.75, 0.44),
                    (1., 0.4),
                ],
                8.,
                C::from_rgb(125, 201, 245),
            );
            path(&[(0.03, 0.8), (0.97, 0.15)], 4., white);
            path(
                &[(0.03, 0.8), (0.97, 0.15)],
                1.6,
                C::from_rgb(252, 207, 132),
            );
            path(&[(0., 0.46), (1., 0.68)], 3.5, white);
            p.circle_filled(at(0.48, 0.56), 10. * scale, blue.gamma_multiply(0.2));
            p.circle_filled(at(0.48, 0.56), 4.4 * scale, white);
            p.circle_filled(at(0.48, 0.56), 3.1 * scale, blue);
            let pin = C::from_rgb(233, 92, 76);
            p.add(egui::Shape::convex_polygon(
                vec![at(0.627, 0.41), at(0.733, 0.41), at(0.68, 0.458)],
                pin,
                Stroke::NONE,
            ));
            p.circle_filled(at(0.68, 0.40), 5.5 * scale, pin);
            p.circle_filled(at(0.68, 0.40), 2. * scale, white);
            p.rect_filled(r(0.04, 0.067, 0.92, 0.08), 8., C::from_black_alpha(20));
            p.rect_filled(r(0.04, 0.06, 0.92, 0.08), 8., white);
            p.circle_stroke(at(0.124, 0.096), 2.2 * scale, Stroke::new(scale, black));
            path(&[(0.14, 0.105), (0.162, 0.115)], 1., black);
            text(0.4, 0.1, 5., "Найти место", black);
            p.circle_filled(at(0.87, 0.1), 5. * scale, blue);
            text(0.87, 0.1, 6., "А", white);
            p.rect_filled(
                r(0., 0.83, 1., 0.17),
                egui::CornerRadius {
                    nw: 4,
                    ne: 4,
                    sw: radius.round() as u8,
                    se: radius.round() as u8,
                },
                white,
            );
            text(0.4, 0.89, 6., "Места поблизости", black);
            p.rect_filled(r(0.08, 0.93, 0.64, 0.01), 2., C::from_gray(212));
        }
        (2, _) => {
            p.rect_filled(rect, radius, C::from_rgb(247, 247, 246));
            p.rect_filled(r(0.06, 0.055, 0.88, 0.052), 6., C::from_gray(232));
            text(0.5, 0.081, 4.7, "Путешествия", C::from_gray(80));
            text(0.5, 0.145, 6.5, "Д А Л Ь", black);
            for i in 0..3 {
                p.rect_filled(r(0.08, 0.133 + 0.011 * i as f32, 0.06, 0.005), 1., black);
            }
            p.rect_filled(r(0., 0.18, 1., 0.30), 0., C::from_rgb(174, 213, 233));
            p.circle_filled(at(0.76, 0.284), 9. * scale, C::from_rgb(255, 244, 204));
            for (step, shade) in [
                C::from_rgb(163, 169, 201),
                C::from_rgb(101, 121, 161),
                C::from_rgb(50, 74, 108),
            ]
            .into_iter()
            .enumerate()
            {
                let dy = step as f32 * 0.053;
                let x = 0.32 + 0.26 * step as f32;
                p.add(egui::Shape::convex_polygon(
                    vec![
                        at(0., 0.42 + dy),
                        at(0., 0.34 + dy),
                        at(x, 0.257 + dy),
                        at(1., 0.36 + dy),
                        at(1., 0.42 + dy),
                    ],
                    shade,
                    Stroke::NONE,
                ));
                if step == 0 {
                    p.add(egui::Shape::convex_polygon(
                        vec![
                            at(0.20, 0.29),
                            at(x, 0.257),
                            at(0.47, 0.28),
                            at(0.34, 0.286),
                        ],
                        white,
                        Stroke::NONE,
                    ));
                }
            }
            p.rect_filled(r(0., 0.429, 1., 0.087), 0., C::from_rgb(152, 187, 211));
            for (x, y, w) in [
                (0.23, 0.448, 0.34),
                (0.62, 0.462, 0.25),
                (0.1, 0.475, 0.5),
                (0.36, 0.495, 0.33),
            ] {
                p.rect_filled(r(x, y, w, 0.006), 1., white.gamma_multiply(0.64));
            }
            text(0.26, 0.56, 4.7, "М А Р Ш Р У Т", C::from_rgb(69, 97, 151));
            text(0.42, 0.615, 7.7, "По тропам гор", black);
            for i in 0..6 {
                p.rect_filled(
                    r(
                        0.09,
                        0.67 + i as f32 * 0.035,
                        if i % 3 == 2 { 0.65 } else { 0.8 },
                        0.009,
                    ),
                    1.,
                    C::from_gray(200),
                );
            }
            path(&[(0.18, 0.905), (0.145, 0.923), (0.18, 0.941)], 1., black);
            path(
                &[(0.38, 0.905), (0.415, 0.923), (0.38, 0.941)],
                1.,
                C::from_gray(160),
            );
            p.rect_stroke(
                r(0.59, 0.908, 0.065, 0.03),
                1.,
                Stroke::new(scale, black),
                egui::StrokeKind::Inside,
            );
            for i in 0..3 {
                p.circle_filled(at(0.857, 0.912 + i as f32 * 0.012), 0.75 * scale, black);
            }
        }
        _ => {
            p.rect_filled(rect, radius, C::from_rgb(10, 65, 68));
            for (i, start) in [0.46, 0.58, 0.71].into_iter().enumerate() {
                let mut wave = egui::Mesh::default();
                for j in 0..=32 {
                    let x = j as f32 / 32.;
                    let y = start + (x * 4.6 + i as f32 * 1.7).sin() * 0.070;
                    let t = if i % 2 == 0 { x } else { 1. - x };
                    let color =
                        C::from_rgb(119, 205, 178).lerp_to_gamma(C::from_rgb(12, 88, 84), t);
                    wave.colored_vertex(at(x, y), color);
                    wave.colored_vertex(at(x, y + 0.13), C::from_rgb(10, 65, 68));
                    if j > 0 {
                        let k = 2 * j;
                        wave.add_triangle(k - 2, k - 1, k);
                        wave.add_triangle(k, k - 1, k + 1);
                    }
                }
                p.add(wave);
            }
            text(0.5, 0.28, 17., "10:42", white);
            text(0.5, 0.355, 5.5, "26 декабря", white);
            p.circle_filled(at(0.5, 0.874), 8. * scale, C::from_white_alpha(34));
            p.circle_stroke(at(0.5, 0.866), 2.3 * scale, Stroke::new(0.9 * scale, white));
            p.rect_filled(r(0.462, 0.867, 0.076, 0.028), 1., white);
        }
    }
    if status != Status::Usb {
        let fg = if index == 2
            || (index == 0 && matches!(status, Status::Running | Status::PauseAfter))
            || (index == 4 && status == Status::Queued)
        {
            black
        } else {
            white
        };
        text(0.17, 0.031, 4.4, "10:42", fg);
        for i in 0..3 {
            let h = 0.008 + i as f32 * 0.006;
            p.rect_filled(r(0.755 + i as f32 * 0.021, 0.041 - h, 0.014, h), 0., fg);
        }
        p.rect_filled(r(0.837, 0.023, 0.069, 0.017), 1., fg);
    }
    p.rect_stroke(
        rect.expand(2.),
        radius + 1.,
        Stroke::new(4_f32, C::from_gray(9)),
        egui::StrokeKind::Middle,
    );
    p.circle_filled(at(0.5, 0.03), 2. * scale, C::from_gray(9));
    p.rect_filled(r(0.34, 0.972, 0.32, 0.008), 1., C::from_gray(116));
}
