//! In-memory walkthroughs. No connection to the runner, vault, clock or devices.
use eframe::egui;

#[derive(Default, PartialEq, Debug, Clone, Copy)]
enum State {
    #[default]
    Draft,
    Active,
    Paused,
    Completed,
    Stopped,
    Failed,
}

impl State {
    fn label(self) -> &'static str {
        match self {
            Self::Draft => "Подготовка",
            Self::Active => "В работе",
            Self::Paused => "На паузе",
            Self::Completed => "Выполнено",
            Self::Stopped => "Остановлено",
            Self::Failed => "Ошибка",
        }
    }
}

struct Plan {
    id: &'static str,
    total: u16,
    done: u16,
    state: State,
    platform: &'static str,
    problem: bool,
    events: Vec<(u16, &'static str)>,
}

impl Plan {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            total: if id == "google_warmup" { 7 } else { 5 },
            done: 0,
            state: State::Draft,
            platform: "Браузер",
            problem: false,
            events: vec![],
        }
    }
    fn google(&self) -> bool {
        self.id == "google_warmup"
    }
    fn max(&self) -> u16 {
        if self.google() {
            365
        } else {
            100
        }
    }
    fn change(&mut self, state: State, message: &'static str) {
        self.state = state;
        self.events.push((self.done, message));
    }
    fn start(&mut self) {
        if self.state != State::Draft || !(1..=self.max()).contains(&self.total) {
            return;
        }
        self.change(State::Active, "План создан");
        if self.problem {
            let code = if self.google() {
                "WARMUP_DEVICE_MISMATCH"
            } else {
                "ACCOUNT_NOT_ASSIGNED"
            };
            self.change(State::Failed, code);
        }
    }
    fn advance(&mut self) {
        if self.state != State::Active {
            return;
        }
        self.done += 1;
        self.change(
            if self.done == self.total {
                State::Completed
            } else {
                State::Active
            },
            if self.google() {
                "День завершён"
            } else {
                "Цикл завершён"
            },
        );
    }
    fn toggle(&mut self) {
        match self.state {
            State::Active => self.change(State::Paused, "Пауза"),
            State::Paused => self.change(State::Active, "План возобновлён"),
            _ => {}
        }
    }
    fn stop(&mut self) {
        if matches!(self.state, State::Paused | State::Active) {
            self.change(State::Stopped, "План завершён вручную");
        }
    }
    fn title(&self) -> &'static str {
        super::history::scenario_title(self.id)
    }
    fn summary(&self) -> String {
        format!(
            "{} · {} · {} {}/{}",
            self.title(),
            self.state.label(),
            if self.google() {
                "дни"
            } else {
                "циклы"
            },
            self.done,
            self.total
        )
    }
    fn form(&mut self, ui: &mut egui::Ui) {
        ui.strong("DEMO-01 · Тестовая запись");
        if !self.google() {
            egui::ComboBox::from_label("Площадка")
                .selected_text(self.platform)
                .show_ui(ui, |ui| {
                    for p in [
                        "Браузер",
                        "YouTube",
                        "Telegram",
                        "VK",
                        "TikTok",
                        "Instagram",
                    ] {
                        ui.selectable_value(&mut self.platform, p, p);
                    }
                });
        }
        let max = self.max();
        ui.horizontal(|ui| {
            ui.label(if self.google() {
                "Срок отлеги (дней)"
            } else {
                "Циклов активности"
            });
            ui.add(egui::DragValue::new(&mut self.total).range(1..=max));
        });
        let problem = if self.google() {
            "Имитировать смену телефона"
        } else {
            "Имитировать отсутствие записи"
        };
        ui.checkbox(&mut self.problem, problem);
        if ui.button("Запустить симуляцию").clicked() {
            self.start()
        }
    }
    fn show(&mut self, ui: &mut egui::Ui) {
        ui.heading(self.title());
        ui.weak("Симуляция в памяти · без телефонов, сети и Хранилища. Один шаг по кнопке. После выхода данные исчезнут.");
        if self.state == State::Draft {
            self.form(ui);
            return;
        }
        ui.label(self.summary());
        if !self.google() {
            ui.label(self.platform);
        }
        crate::chrome::progress_bar(
            ui,
            self.done as f32 / self.total.max(1) as f32,
            &format!("Выполнено {} из {}", self.done, self.total),
        );
        ui.horizontal_wrapped(|ui| {
            if matches!(self.state, State::Paused | State::Active) {
                if ui
                    .add_enabled(
                        self.state == State::Active,
                        egui::Button::new(if self.google() {
                            "Запустить день"
                        } else {
                            "Запустить цикл"
                        }),
                    )
                    .clicked()
                {
                    self.advance()
                }
                if ui
                    .button(if self.state == State::Paused {
                        "Продолжить"
                    } else {
                        "Пауза"
                    })
                    .clicked()
                {
                    self.toggle()
                }
                if ui.button("Завершить план").clicked() {
                    self.stop()
                }
            } else if ui.button("Очистить отчёт и создать новый план").clicked()
            {
                *self = Self::new(self.id);
            }
        });
        if !self.events.is_empty() {
            ui.strong("Отчёт · DEMO-01");
            for (step, text) in self.events.iter().rev() {
                ui.label(format!("{step} / {}   {text}", self.total));
            }
        }
    }
}

pub(super) struct Plans {
    items: [Plan; 2],
    selected: Option<usize>,
}
impl Default for Plans {
    fn default() -> Self {
        Self {
            items: [Plan::new("account_warmup"), Plan::new("google_warmup")],
            selected: None,
        }
    }
}
impl Plans {
    pub fn select(&mut self, id: &str) {
        self.selected = self.items.iter().position(|p| p.id == id);
    }
    pub fn title(&self) -> Option<&'static str> {
        self.selected.map(|i| self.items[i].title())
    }
    pub fn links(&mut self, ui: &mut egui::Ui, active: bool) -> bool {
        let mut clicked = false;
        for (i, p) in self.items.iter().enumerate() {
            if p.state != State::Draft
                && active == matches!(p.state, State::Active | State::Paused)
                && ui.button(format!("Демо · {}", p.summary())).clicked()
            {
                self.selected = Some(i);
                clicked = true;
            }
        }
        clicked
    }
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<&'static str> {
        let p = &mut self.items[self.selected?];
        ui.push_id(p.id, |ui| {
            p.show(ui);
            ui.separator();
            ui.button("Открыть архив").clicked().then_some(p.id)
        })
        .inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plans_are_independent_and_pause_blocks_steps() {
        let mut plans = Plans::default();
        for p in &mut plans.items {
            p.start();
            p.advance();
        }
        plans.items[0].toggle();
        plans.items[0].advance();
        plans.items[1].advance();
        assert_eq!(plans.items[0].done, 1);
        assert_eq!(plans.items[1].done, 2);
        plans.items[0].toggle();
        plans.items[0].advance();
        plans.items[0].stop();
        plans.items[0].start();
        plans.items[0].advance();
        assert_eq!(plans.items[0].done, 2);
        assert_eq!(plans.items[0].state, State::Stopped);
    }
    #[test]
    fn limits_and_completion() {
        for p in &mut Plans::default().items {
            for n in [0, p.max() + 1] {
                p.total = n;
                p.start();
                assert!(p.events.is_empty());
            }
            p.total = p.max();
            p.start();
            for _ in 0..=p.max() {
                p.advance()
            }
            p.stop();
            assert_eq!(p.state, State::Completed);
            assert_eq!(p.done, p.max());
        }
    }
    #[test]
    fn simulated_failure_never_advances() {
        for p in &mut Plans::default().items {
            p.problem = true;
            p.start();
            p.advance();
            p.toggle();
            assert_eq!(p.state, State::Failed);
            assert_eq!(p.done, 0);
            assert_eq!(p.events.len(), 2);
        }
    }
}
