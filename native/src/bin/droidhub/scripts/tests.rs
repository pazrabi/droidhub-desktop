use super::*;
use egui::{Event, Pos2, Rect};
use serde_json::{json, Value};

fn ready(s: &str, transport: &str) -> Value {
    json!({"serial":s, "transport":transport, "status":"ready", "usb":format!("2-{transport}")})
}

#[test]
fn each_script_has_its_own_card_and_matches_filters_independently() {
    let mut desk = Desk::default();
    let mut tasks = desk.demo.tasks();
    tasks.swap(0, 4);
    let visible = desk.visible_tasks(&tasks);
    assert_eq!(visible.len(), 5);
    assert_eq!(visible[0].target.serial, visible[1].target.serial);
    assert_ne!(visible[0].target.key, visible[1].target.key);
    assert_eq!(visible[0].status, Status::Running);
    assert_eq!(visible[1].status, Status::Queued);
    desk.filter = Filter::Attention;
    let attention = desk.visible_tasks(&tasks);
    assert_eq!(attention.len(), 1);
    assert_eq!(attention[0].primary, Action::Usb);
    desk.filter = Filter::Pending;
    assert_eq!(desk.visible_tasks(&tasks).len(), 2);
    desk.mode = ModeFilter::OneShot;
    desk.search = Some("  ЧЕРНый ".into());
    let pending = desk.visible_tasks(&tasks);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].target.key, Key::Demo(4));
    desk.reset_filters();
    assert_eq!(desk.visible_tasks(&tasks).len(), 5);
}

#[test]
fn repeated_titles_keep_their_numbers_across_status_filters_and_other_phones() {
    let mut tasks = demo::Example::default().tasks();
    tasks.retain(|t| matches!(t.target.key, Key::Demo(0 | 1 | 4)));
    for t in &mut tasks {
        t.title = "Диагностика телефона".into();
    }
    let queued = tasks[2].target.clone();
    Task::label_repeats(&mut tasks);
    assert_eq!(tasks[0].title, "Диагностика телефона  #1");
    assert_eq!(tasks[1].title, "Диагностика телефона");
    let desk = Desk {
        filter: Filter::Pending,
        search: Some("#2".into()),
        ..Default::default()
    };
    let visible = desk.visible_tasks(&tasks);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].target, queued);
}

#[test]
fn names_and_anonymous_schedules_never_identify_a_phone() {
    let desk = Desk::default();
    let mut tasks = desk.demo.tasks();
    tasks.truncate(2);
    tasks[0].name = "Pixel".into();
    tasks[1].name = "Pixel".into();
    for n in 1..=2 {
        let job = schedule_ui::Activity {
            local: None,
            cells: [
                format!("Задание {n}"),
                "Pixel".into(),
                "По расписанию".into(),
                "—".into(),
            ],
            note: "Пример".into(),
        };
        tasks.push(Task::schedule(&job));
    }
    let visible = desk.visible_tasks(&tasks);
    assert_eq!(visible.len(), 4);
    let anonymous: Vec<_> = visible
        .iter()
        .filter(|t| t.target.serial.is_empty())
        .collect();
    assert_eq!(anonymous.len(), 2);
    assert_ne!(anonymous[0].target.key, anonymous[1].target.key);
    assert_eq!(transport(&[ready("Pixel", "7")], ""), None);
}

#[test]
fn watching_one_phone_does_not_opt_in_the_rest_of_the_park() {
    let mut desk = Desk::default();
    assert!(!desk.screens_visible());
    desk.open_plan("test".into());
    desk.set_screens(true);
    assert!(desk.screens_visible());
    desk.overview();
    assert!(!desk.screens_visible());
    desk.set_screens(true);
    desk.open_plan("test2".into());
    assert!(desk.screens_visible());
    desk.set_screens(false);
    assert!(!desk.screens_visible());
    desk.overview();
    assert!(desk.screens_visible());
    desk.view = View::NoPreview;
    assert!(!desk.screens_visible());
}

#[test]
fn report_back_keeps_the_session_or_returns_to_the_history_that_opened_it() {
    let mut park = Park {
        page: 1,
        scripts_tab: 3,
        ..Default::default()
    };
    let target = Target {
        key: Key::Run("rust-2-1".into()),
        serial: "A".into(),
    };
    park.desk.focus = Some(target.clone());
    park.desk.filter = Filter::Live;
    park.actions
        .open_report(history::History::following("rust-2-1"));
    assert_eq!(park.back_destination(), (0, "Сеанс"));
    park.scripts_back();
    assert_eq!(park.desk.focus, Some(target));
    assert_eq!(park.scripts_tab, 0);
    park.scripts_back();
    assert_eq!(park.desk.focus, None);
    assert!(park.desk.filter == Filter::Live);
    park.scripts_tab = 3;
    park.actions.report.as_mut().unwrap().return_tab = 2;
    assert_eq!(park.back_destination(), (2, "История"));
    park.scripts_back();
    assert_eq!(park.scripts_tab, 2);
    park.scripts_back();
    assert_eq!(park.scripts_tab, 0);
    park.scripts_tab = 3;
    park.actions.report = None;
    assert_eq!(park.back_destination(), (1, "Каталог"));
    park.desk.empty = true;
    assert_eq!(park.back_destination(), (0, "Каталог"));
}

#[test]
fn demo_observation_renders_the_same_action_history_as_a_live_session() {
    let ctx = egui::Context::default();
    chrome::theme(&ctx);
    let mut park = Park {
        page: 1,
        demo: true,
        ..Default::default()
    };
    let tasks = park.desk.demo.tasks();
    park.desk.focus = Some(tasks[0].target.clone());
    let output = ctx.run(input(724., 540., vec![]), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            park.scripts_header(ui);
            park.scripts_control_center(ui, false);
        });
    });
    let texts = labels(output);
    let y = |label: &str| texts.iter().find(|(t, _)| t == label).unwrap().1.y;
    assert!(y("История действий") < y("Просмотр карты"));
    assert!(y("Просмотр карты") < y("Проверка региона Google"));
    assert!(y("Проверка региона Google") < y("Подключение USB"));
    assert!(y("Подключение USB") < 500.);
    assert!(!park.desk.screens_visible());
    assert!(!park.actions.busy());
}

#[test]
fn only_a_fresh_unambiguous_usb_target_can_prefill_a_launch() {
    let ctx = egui::Context::default();
    let mut task = demo::Example::default().tasks().remove(0);
    task.target = Target {
        key: Key::Plan("sample".into()),
        serial: "A".into(),
    };
    let run = |rows, fresh, demo| {
        let mut park = Park {
            rows,
            demo,
            ..Park::default()
        };
        park.selected.insert("B".into(), "2".into());
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default()
                .show(ctx, |ui| park.desk_action(ui, &task, Action::Start, fresh));
        });
        assert_eq!(park.selected, BTreeMap::from([("B".into(), "2".into())]));
        assert!(!park.actions.busy());
        park
    };
    let a = ready("A", "1");
    let b = ready("B", "2");
    let valid = run(vec![a.clone(), b.clone()], true, false);
    assert!(valid.phone_launch_pending);
    assert_eq!(valid.scripts_tab, 1);
    assert_eq!(
        valid.workspace.targets,
        BTreeMap::from([("A".into(), "1".into())])
    );
    for other in [
        run(vec![a.clone(), a.clone()], true, false),
        run(vec![a.clone(), ready("B", "1")], true, false),
        run(vec![b], true, false),
        run(vec![a.clone()], false, false),
        run(vec![a], true, true),
        run(
            vec![json!({"serial":"A","transport":"1","status":"ready"})],
            true,
            false,
        ),
    ] {
        assert!(!other.phone_launch_pending);
        assert!(other.workspace.targets.is_empty());
        assert_eq!(other.scripts_tab, 0);
    }
}

fn input(width: f32, height: f32, events: Vec<Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, height))),
        events,
        ..Default::default()
    }
}

fn labels(out: egui::FullOutput) -> Vec<(String, Pos2)> {
    out.shapes
        .into_iter()
        .filter_map(|s| match s.shape {
            egui::Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos)),
            _ => None,
        })
        .collect()
}

fn pointer(pos: Pos2, pressed: bool) -> Vec<Event> {
    vec![
        Event::PointerMoved(pos),
        Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        },
    ]
}

#[test]
fn eight_jobs_on_one_phone_have_independent_buttons_and_stable_card_widths() {
    let mut tasks: Vec<_> = (1..=8)
        .map(|n| {
            Task::schedule(&schedule_ui::Activity {
                local: Some((format!("job-{n}"), "readiness".into(), "USB1".into())),
                cells: [
                    "Проверка".into(),
                    "RMX3690".into(),
                    "По расписанию".into(),
                    format!("До 0{n}.01"),
                ],
                note: format!("Задание {n}"),
            })
        })
        .collect();
    Task::label_repeats(&mut tasks);
    let desk = Desk::default();
    let visible = desk.visible_tasks(&tasks);
    let thumbnails = viewer::Thumbnails::default();
    for view in [View::Normal, View::Compact, View::NoPreview] {
        let ctx = egui::Context::default();
        chrome::theme(&ctx);
        let draw = |count, events| {
            let mut action = None;
            let output = ctx.run(input(1020., 1080., events), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let mut frames = cards::Frames {
                        sources: &thumbnails,
                        candidates: Default::default(),
                        rows: &[],
                        enabled: false,
                        demo: false,
                    };
                    action = cards::grid(ui, &visible[..count], &mut frames, view)
                        .map(|(task, a)| (task.target.key.clone(), a));
                });
            });
            (labels(output), action)
        };
        let first = draw(1, vec![]).0;
        let all = draw(8, vec![]).0;
        // The right-aligned status must not move when only one card is left.
        let status_x =
            |labels: &[(String, Pos2)]| labels.iter().find(|(t, _)| t == "По плану").unwrap().1.x;
        assert_eq!(status_x(&first), status_x(&all), "{view:?}");
        for i in 1..=8 {
            assert!(all.iter().any(|(t, _)| t == &format!("Проверка  #{i}")));
        }
        for label in ["RMX3690", "По плану"] {
            assert_eq!(
                all.iter().filter(|(t, _)| t == label).count(),
                8,
                "{view:?} {label}"
            );
        }
        assert!(
            !all.iter().any(|(t, _)| t == "Подробнее"),
            "{view:?} should not render Подробнее button on cards"
        );
        for (i, (_, at)) in all
            .iter()
            .filter(|(t, _)| t.starts_with("Проверка  #"))
            .enumerate()
        {
            let pos = *at + vec2(3., 6.);
            assert!(draw(8, pointer(pos, true)).1.is_none());
            assert_eq!(
                draw(8, pointer(pos, false)).1,
                Some((tasks[i].target.key.clone(), Action::Open)),
                "{view:?} card {i}"
            );
        }
    }
}

#[test]
fn whole_card_opens_details_and_only_the_menu_can_resume_a_paused_plan() {
    let mut paused = demo::Example::default().tasks().remove(0);
    paused.target.key = Key::Plan("paused-plan".into());
    paused.status = Status::Paused;
    paused.primary = Action::Resume;
    let thumbnails = viewer::Thumbnails::default();
    for view in [View::Normal, View::Compact, View::NoPreview] {
        let ctx = egui::Context::default();
        chrome::theme(&ctx);
        let draw = |events| {
            let mut action = None;
            let mut id = egui::Id::NULL;
            let output = ctx.run(input(1020., 720., events), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let mut frames = cards::Frames {
                        sources: &thumbnails,
                        candidates: Default::default(),
                        rows: &[],
                        enabled: false,
                        demo: false,
                    };
                    id = ui.id().with(egui::Id::new(("task", &paused.target)));
                    action = cards::grid(ui, &[&paused], &mut frames, view).map(|(_, a)| a);
                });
            });
            (action, labels(output), id)
        };
        let (_, text, id) = draw(vec![]);
        let area = ctx.read_response(id.with("details")).unwrap().rect;
        let menu = ctx.read_response(id.with("actions")).unwrap().rect;
        let click = |pos| {
            assert_eq!(draw(pointer(pos, true)).0, None);
            draw(pointer(pos, false)).0
        };
        assert!(!text.iter().any(|(t, _)| t == "Возобновить"));
        for pos in [
            area.left_top() + vec2(16., 3.),
            area.left_center() + vec2(4., 0.),
            area.left_center() + vec2(42., 0.),
            area.center(),
            area.right_center() - vec2(3., 0.),
            area.center_bottom() - vec2(0., 3.),
            menu.left_center() - vec2(1., 0.),
            menu.right_center() + vec2(1., 0.),
        ]
        .into_iter()
        .chain(text.iter().map(|(_, pos)| *pos + vec2(2., 4.)))
        {
            assert_eq!(click(pos), Some(Action::Open), "{view:?} at {pos:?}");
        }
        assert_eq!(click(area.right_center() + vec2(3., 0.)), None);
        let start = area.center();
        let end = start - vec2(0., 40.);
        assert_eq!(draw(pointer(start, true)).0, None);
        assert_eq!(draw(vec![Event::PointerMoved(end)]).0, None);
        assert_eq!(draw(pointer(end, false)).0, None);
        assert_eq!(click(menu.center()), None);
        assert!(egui::Popup::is_any_open(&ctx));
        let options = draw(vec![]).1;
        let resume = options.iter().find(|(t, _)| t == "Возобновить").unwrap().1;
        assert_eq!(click(resume + vec2(4., 5.)), Some(Action::Resume));
        assert!(!egui::Popup::is_any_open(&ctx));
    }
}

#[test]
fn native_desk_keeps_rows_separate_and_controls_on_screen() {
    for (width, height) in [(724., 540.), (817., 630.), (1004., 720.)] {
        let ctx = egui::Context::default();
        chrome::theme(&ctx);
        let mut park = Park {
            page: 1,
            demo: true,
            ..Default::default()
        };
        let mut texts = Vec::new();
        for _ in 0..2 {
            texts = labels(ctx.run(input(width, height, vec![]), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    park.scripts_header(ui);
                    ui.add_space(8.);
                    park.scripts_control_center(ui, false);
                });
            }));
        }
        let at = |label: &str| {
            texts
                .iter()
                .find(|(t, _)| t == label)
                .unwrap_or_else(|| panic!("{width}: {label}"))
                .1
        };
        let live = at("Прогрев Google  ·  DE");
        let queued = at("Диагностика телефона");
        assert_eq!(live.y, queued.y);
        assert!(queued.x > live.x + 250.);
        assert_eq!(texts.iter().filter(|(t, _)| t == "Чёрный").count(), 2);
        assert!(at("Белый").y > at("День 9 · Просмотр карты").y + 12.);
        assert_eq!(at("Белый").y, at("Синий").y);
        assert!(at("Синий").x > at("Белый").x + 250.);
        let second_row_footer = at("Подключите кабель");
        assert!(second_row_footer.y + 16. < height - 20.);
        assert!(!texts.iter().any(|(t, _)| t == "Подробнее"));
        assert!(!park.actions.busy() && park.desk.focus.is_none());
    }
}

fn key(key: egui::Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    }
}

#[test]
fn keyboard_opens_a_schedule_as_a_schedule_even_while_another_run_is_active() {
    let desk = Desk::default();
    let mut tasks = desk.demo.tasks();
    tasks.truncate(1);
    tasks[0].target.key = Key::Run("rust-1-2".into());
    let scheduled = Task::schedule(&schedule_ui::Activity {
        local: Some((
            "daily".into(),
            "readiness".into(),
            tasks[0].target.serial.clone(),
        )),
        cells: [
            "Проверка".into(),
            tasks[0].name.clone(),
            "По расписанию".into(),
            "Завтра".into(),
        ],
        note: "daily".into(),
    });
    tasks.push(scheduled);
    let ctx = egui::Context::default();
    let thumbnails = viewer::Thumbnails::default();
    let draw = |focus: Option<usize>, events| {
        let mut clicked = None;
        let _ = ctx.run(input(890., 520., events), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut frames = cards::Frames {
                    sources: &thumbnails,
                    candidates: Default::default(),
                    rows: &[],
                    enabled: false,
                    demo: false,
                };
                if let Some(i) = focus {
                    let id = ui
                        .id()
                        .with(egui::Id::new(("task", &tasks[i].target)))
                        .with("details");
                    ui.memory_mut(|m| m.request_focus(id));
                }
                if let Some((task, action)) =
                    cards::grid(ui, &desk.visible_tasks(&tasks), &mut frames, View::Normal)
                {
                    clicked = Some((task.target.key.clone(), action));
                }
            });
        });
        clicked
    };
    draw(None, vec![]);
    draw(Some(1), vec![]);
    assert_eq!(
        draw(None, vec![key(egui::Key::Enter)]),
        Some((Key::Schedule("daily".into()), Action::Open))
    );
    draw(Some(0), vec![]);
    assert_eq!(
        draw(None, vec![key(egui::Key::Enter)]),
        Some((Key::Run("rust-1-2".into()), Action::Observe))
    );
}

#[test]
fn queued_card_opens_its_own_session_and_escape_returns_to_the_same_filter() {
    let ctx = egui::Context::default();
    chrome::theme(&ctx);
    let mut park = Park {
        page: 1,
        demo: true,
        ..Default::default()
    };
    park.desk.search = Some("Чёрный".into());
    let draw = |park: &mut Park, events| {
        labels(ctx.run(input(990., 720., events), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                park.scripts_header(ui);
                ui.add_space(8.);
                park.scripts_control_center(ui, false);
            });
        }))
    };
    draw(&mut park, vec![]);
    let texts = draw(&mut park, vec![]);
    let pos = texts
        .iter()
        .find(|(t, _)| t == "Диагностика телефона")
        .unwrap()
        .1
        + vec2(3., 6.);
    for pressed in [true, false] {
        draw(&mut park, pointer(pos, pressed));
    }
    assert_eq!(park.desk.focus.as_ref().unwrap().key, Key::Demo(4));
    let detail = draw(&mut park, vec![]);
    assert!(detail.iter().any(|(t, _)| t == "После прогрева Google"));
    draw(&mut park, vec![key(egui::Key::Escape)]);
    assert!(!park.desk.focused());
    assert_eq!(park.desk.search.as_deref(), Some("Чёрный"));
    assert!(!park.actions.busy());
}

#[test]
fn compact_layout_shows_more_scripts_without_hiding_actions() {
    let ctx = egui::Context::default();
    chrome::theme(&ctx);
    let desk = Desk::default();
    let tasks = desk.demo.tasks();
    let thumbnails = viewer::Thumbnails::default();
    for (view, columns) in [(View::Normal, 2), (View::Compact, 3), (View::NoPreview, 4)] {
        let out = ctx.run(input(1020., 720., vec![]), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut frames = cards::Frames {
                    sources: &thumbnails,
                    candidates: Default::default(),
                    rows: &[],
                    enabled: false,
                    demo: true,
                };
                cards::grid(ui, &desk.visible_tasks(&tasks), &mut frames, view);
            });
        });
        let cells = labels(out);
        let y = cells.iter().find(|(name, _)| name == "Чёрный").unwrap().1.y;
        let in_first = cells
            .iter()
            .filter(|(name, at)| {
                ["Чёрный", "Синий", "Белый", "Мята"].contains(&name.as_str())
                    && (at.y - y).abs() < 1.
            })
            .count();
        assert_eq!(in_first, columns, "{view:?}");
        assert_eq!(cells.iter().filter(|(s, _)| s == "Наблюдать").count(), 2);
        assert_eq!(cells.iter().filter(|(s, _)| s == "По плану").count(), 1);
        assert_eq!(cells.iter().filter(|(s, _)| s == "В очереди").count(), 1);
        assert!(cells.iter().any(|(s, _)| s == "Нет USB"));
        assert!(!cells.iter().any(|(s, _)| s == "Подробнее"));
    }
}

#[test]
fn google_warmup_maps_to_existing_continuous_mode_without_renaming_ui() {
    assert_eq!(
        ScenarioKind::for_scenario("google_warmup"),
        ScenarioKind::Continuous
    );
    assert_eq!(
        ScenarioKind::for_scenario("account_warmup"),
        ScenarioKind::Continuous
    );
    assert_eq!(
        ScenarioKind::for_scenario("full_diagnostics"),
        ScenarioKind::OneShot
    );
    assert_eq!(ScenarioKind::Continuous.section_title(), "Постоянные");
    assert_eq!(ScenarioKind::Scheduled.section_title(), "Фоновые");
    assert_eq!(ScenarioKind::OneShot.section_title(), "Разовые");
}
