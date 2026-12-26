//! Управление профилями каскадов Desktop (`network-module.sqlite3`).
//!
//! Модуль показывает и изменяет только таблицу `cascade_profiles` и только по
//! явному действию пользователя. Секретные поля `vless_template` и `notes`,
//! изменяются без загрузки прежних значений.
//! Каждое изменение выполняется в транзакции и проверяет `updated_at`, чтобы
//! не перезаписать профиль, изменённый в другом месте.

use eframe::egui::{self, RichText};
use rusqlite::{
    Connection, ErrorCode, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const BUSY_TIMEOUT: Duration = Duration::from_millis(500);
const TABLE: &str = "cascade_profiles";
const PROTOCOLS: [&str; 4] = ["vless_cascade", "http_proxy", "socks5_proxy", "direct"];

/// Полная схема таблицы профилей совпадает с `desktop/network_store.py`.
/// Создаётся только по явному действию «Сохранить» для нового профиля и
/// только если таблицы ещё нет. `PRAGMA user_version` не меняется, чтобы
/// Desktop-версия сама создала остальные таблицы.
const CREATE_TABLE: &str = "
CREATE TABLE IF NOT EXISTS cascade_profiles (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    protocol TEXT NOT NULL,
    entry_host TEXT NOT NULL,
    entry_port INTEGER NOT NULL,
    exit_host TEXT NOT NULL,
    exit_port INTEGER NOT NULL,
    expected_country TEXT NOT NULL,
    vless_template TEXT NOT NULL,
    notes TEXT NOT NULL,
    is_active INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
)";

#[derive(Debug, Clone)]
struct Row {
    id: String,
    name: String,
    protocol: String,
    entry_host: String,
    entry_port: i64,
    exit_host: String,
    exit_port: i64,
    country: String,
    is_active: bool,
    updated_at: String,
}

#[derive(Debug, Clone)]
struct Input {
    name: String,
    protocol: String,
    entry_host: String,
    entry_port: i64,
    exit_host: String,
    exit_port: i64,
    country: String,
}

#[derive(Clone)]
struct Draft {
    extra: Extra,
    active: bool,
    id: Option<String>,
    base: String,
    name: String,
    protocol: String,
    entry_host: String,
    entry_port: String,
    exit_host: String,
    exit_port: String,
    country: String,
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            extra: Extra::default(),
            active: false,
            id: None,
            base: String::new(),
            name: String::new(),
            protocol: PROTOCOLS[0].to_owned(),
            entry_host: String::new(),
            entry_port: "443".to_owned(),
            exit_host: String::new(),
            exit_port: "8443".to_owned(),
            country: String::new(),
        }
    }
}

impl Draft {
    fn from_row(row: &Row) -> Self {
        Self {
            extra: Extra::default(),
            active: row.is_active,
            id: Some(row.id.clone()),
            base: row.updated_at.clone(),
            name: row.name.clone(),
            protocol: row.protocol.clone(),
            entry_host: row.entry_host.clone(),
            entry_port: row.entry_port.to_string(),
            exit_host: row.exit_host.clone(),
            exit_port: row.exit_port.to_string(),
            country: row.country.clone(),
        }
    }

    fn input(&self) -> Result<Input, String> {
        let name = clean_name(&self.name)?;
        let protocol = if PROTOCOLS.contains(&self.protocol.as_str()) {
            self.protocol.clone()
        } else {
            PROTOCOLS[0].to_owned()
        };
        Ok(Input {
            name,
            protocol,
            entry_host: clean_host(&self.entry_host)?,
            entry_port: if self.entry_port.trim().is_empty() {
                443
            } else {
                parse_port(&self.entry_port, "Порт входа")?
            },
            exit_host: clean_host(&self.exit_host)?,
            exit_port: if self.exit_port.trim().is_empty() {
                8443
            } else {
                parse_port(&self.exit_port, "Порт выхода")?
            },
            country: clean_country(&self.country)?,
        })
    }
}

#[derive(Debug, Clone)]
enum Pending {
    Activate {
        id: String,
        name: String,
        base: String,
    },
    Delete {
        id: String,
        name: String,
        base: String,
    },
}

#[derive(Default, Clone)]
struct Extra {
    template: zeroize::Zeroizing<String>,
    notes: zeroize::Zeroizing<String>,
    reset_template: bool,
    reset_notes: bool,
}
impl Extra {
    fn changes(&self) -> Result<(Option<&str>, Option<&str>), String> {
        let template = if self.reset_template {
            Some("")
        } else if self.template.trim().is_empty() {
            None
        } else {
            Some(self.template.trim())
        };
        let notes = if self.reset_notes {
            Some("")
        } else if self.notes.trim().is_empty() {
            None
        } else {
            Some(self.notes.as_str())
        };
        if template.is_some_and(|s| s.len() > 16384 || s.chars().any(char::is_control))
            || notes.is_some_and(|s| s.len() > 65536 || s.contains(char::from(0)))
        {
            return Err("Проверьте длину и формат полей".into());
        }
        Ok((template, notes))
    }
}
struct PingState {
    cascade_id: String,
    started: Instant,
    entry: Option<super::network::Timing>,
    exit: Option<super::network::Timing>,
    rx: Option<
        mpsc::Receiver<(
            Option<super::network::Timing>,
            Option<super::network::Timing>,
        )>,
    >,
}

impl PingState {
    fn start(row: &Row) -> Self {
        let entry_host = row.entry_host.clone();
        let entry_port = row.entry_port;
        let exit_host = row.exit_host.clone();
        let exit_port = row.exit_port;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let e1 = (!entry_host.trim().is_empty())
                .then(|| super::network::measure_node(&entry_host, entry_port));
            let e2 = (!exit_host.trim().is_empty())
                .then(|| super::network::measure_node(&exit_host, exit_port));
            let _ = tx.send((e1, e2));
        });
        Self {
            cascade_id: row.id.clone(),
            started: Instant::now(),
            entry: None,
            exit: None,
            rx: Some(rx),
        }
    }

    fn poll(&mut self) -> bool {
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok((entry, exit)) => {
                    self.entry = entry;
                    self.exit = exit;
                    self.rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => return true,
            }
        }
        false
    }
}

#[derive(Default)]
pub struct Profiles {
    demo: Option<Connection>,
    pub(super) changed: bool,
    path: PathBuf,
    loaded: bool,
    rows: Vec<Row>,
    selected: Option<String>,
    error: Option<String>,
    notice: Option<String>,
    draft: Option<Draft>,
    pending: Option<Pending>,
    ping: Option<PingState>,
}

impl Profiles {
    pub(super) fn close_editor(&mut self) {
        self.draft = None;
        self.pending = None;
    }
    pub(super) fn preview(ui: &mut egui::Ui) {
        Self::table(ui, &[], None);
        ui.horizontal_wrapped(|ui| {
            for label in ["Добавить каскад…", "Изменить", "Активировать", "Удалить"]
            {
                ui.add_enabled(false, egui::Button::new(label));
            }
        });
    }

    fn table(ui: &mut egui::Ui, rows: &[Row], selected: Option<&str>) -> Option<(String, bool)> {
        let mut choice = None;
        super::chrome::surface().inner_margin(10).show(ui, |ui| {
            let total_w = ui.available_width().max(640.);
            ui.set_width(total_w);
            let fracs = [0.22, 0.14, 0.22, 0.22, 0.10, 0.10];
            let headings = [
                "Название",
                "Протокол",
                "Мост (Entry)",
                "Выход (Exit)",
                "Страна",
                "Активен",
            ];
            let (head_rect, _) =
                ui.allocate_exact_size(egui::vec2(total_w, 34.), egui::Sense::hover());
            ui.painter()
                .rect_filled(head_rect, 6., crate::chrome::colors().control);
            ui.painter().hline(
                head_rect.x_range(),
                head_rect.bottom(),
                egui::Stroke::new(1_f32, crate::chrome::colors().line),
            );
            let mut x = head_rect.left();
            for (label, frac) in headings.iter().zip(fracs) {
                let w = total_w * frac;
                let cell = egui::Rect::from_min_size(
                    egui::pos2(x, head_rect.top()),
                    egui::vec2(w, head_rect.height()),
                );
                ui.painter()
                    .with_clip_rect(cell.intersect(ui.clip_rect()))
                    .text(
                        cell.left_center() + egui::vec2(8., 0.),
                        egui::Align2::LEFT_CENTER,
                        *label,
                        super::chrome::bold(ui, 12.5),
                        crate::chrome::colors().muted,
                    );
                x += w;
            }
            if rows.is_empty() {
                ui.add_space(36.);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("Нет сохранённых каскадов")
                            .font(super::chrome::bold(ui, 15.)),
                    );
                    ui.add_space(4.);
                    ui.weak("Нажмите «Добавить каскад…», чтобы создать первый профиль.");
                });
                ui.add_space(36.);
                return;
            }
            egui::ScrollArea::vertical()
                .id_salt("profiles_list")
                .max_height(240.)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for row in rows {
                        let (rect, resp) =
                            ui.allocate_exact_size(egui::vec2(total_w, 34.), egui::Sense::click());
                        let is_selected = selected == Some(row.id.as_str());
                        if is_selected {
                            ui.painter()
                                .rect_filled(rect, 6., ui.visuals().selection.bg_fill);
                        } else if resp.hovered() {
                            ui.painter()
                                .rect_filled(rect, 6., crate::chrome::colors().hover);
                        }
                        ui.painter().hline(
                            rect.x_range(),
                            rect.bottom(),
                            egui::Stroke::new(
                                1_f32,
                                crate::chrome::colors().line.gamma_multiply(0.5),
                            ),
                        );
                        let cells = [
                            row.name.clone(),
                            protocol_title(&row.protocol).to_owned(),
                            format!("{}:{}", dash(&row.entry_host), row.entry_port),
                            format!("{}:{}", dash(&row.exit_host), row.exit_port),
                            dash(&row.country).to_owned(),
                            if row.is_active { "Да" } else { "Нет" }.to_owned(),
                        ];
                        let mut x = rect.left();
                        for (i, (value, frac)) in cells.into_iter().zip(fracs).enumerate() {
                            let w = total_w * frac;
                            let cell = egui::Rect::from_min_size(
                                egui::pos2(x, rect.top()),
                                egui::vec2(w, rect.height()),
                            );
                            let font = if matches!(i, 2 | 3) {
                                egui::FontId::monospace(12.5)
                            } else {
                                egui::FontId::proportional(13.5)
                            };
                            let color = if i == 5 && !row.is_active {
                                crate::chrome::colors().muted
                            } else {
                                ui.visuals().text_color()
                            };
                            let mut job =
                                egui::text::LayoutJob::simple_singleline(value, font, color);
                            job.wrap =
                                egui::text::TextWrapping::truncate_at_width((w - 14.).max(1.));
                            let galley = ui.painter().layout_job(job);
                            ui.painter()
                                .with_clip_rect(cell.intersect(ui.clip_rect()))
                                .galley(
                                    egui::pos2(
                                        cell.left() + 8.,
                                        cell.center().y - galley.size().y * 0.5,
                                    ),
                                    galley,
                                    color,
                                );
                            x += w;
                        }
                        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.clicked() || resp.double_clicked() {
                            choice = Some((row.id.clone(), resp.double_clicked()));
                        }
                    }
                });
        });
        choice
    }

    pub fn show(&mut self, ui: &mut egui::Ui, path: &std::path::Path) {
        if self.path.as_path() != path || self.demo.is_some() {
            self.demo = None;
            self.reset(path);
            if path.is_file() {
                self.reload();
            } else {
                self.loaded = true;
            }
        }
        self.content(ui);
    }

    pub(super) fn demo_active(&self) -> Option<&str> {
        self.demo.as_ref()?;
        self.rows
            .iter()
            .find(|r| r.is_active)
            .map(|r| r.name.as_str())
    }

    pub(super) fn show_demo(&mut self, ui: &mut egui::Ui) {
        if self.demo.is_none() {
            self.reset(Path::new(""));
            match Connection::open_in_memory() {
                Ok(db) => self.demo = Some(db),
                Err(_) => {
                    ui.label("Не удалось открыть демобазу.");
                    return;
                }
            }
            self.reload();
        }
        ui.weak(
            "Демо · профили хранятся до закрытия приложения. Подключения к серверам отключены.",
        );
        self.content(ui);
    }

    fn content(&mut self, ui: &mut egui::Ui) {
        let mut reload = false;
        let mut create = false;
        let ping_busy = self.ping.as_mut().is_some_and(PingState::poll);
        if ping_busy {
            ui.ctx().request_repaint_after(Duration::from_millis(120));
        }
        super::chrome::toolbar(ui, |ui| {
            if let Some(row) = self
                .rows
                .iter()
                .find(|row| Some(&row.id) == self.selected.as_ref())
                .cloned()
            {
                if ui.button("Редактировать…").clicked() {
                    self.draft = Some(Draft::from_row(&row));
                    self.pending = None;
                    self.notice = None;
                    self.error = None;
                }
                if ui
                    .add_enabled(!row.is_active, egui::Button::new("Сделать активным"))
                    .clicked()
                {
                    self.pending = Some(Pending::Activate {
                        id: row.id.clone(),
                        name: row.name.clone(),
                        base: row.updated_at.clone(),
                    });
                    self.draft = None;
                    self.notice = None;
                    self.error = None;
                }
                let has_hosts =
                    !row.entry_host.trim().is_empty() || !row.exit_host.trim().is_empty();
                if self.demo.is_none()
                    && ui
                        .add_enabled(
                            has_hosts && !ping_busy,
                            egui::Button::new(if ping_busy {
                                "Проверка…"
                            } else {
                                "Проверить пинг"
                            }),
                        )
                        .on_hover_text("Проверить TCP-доступность моста и выходного сервера")
                        .clicked()
                {
                    self.ping = Some(PingState::start(&row));
                }
                if ui.add(super::chrome::destructive("Удалить")).clicked() {
                    self.pending = Some(Pending::Delete {
                        id: row.id.clone(),
                        name: row.name.clone(),
                        base: row.updated_at.clone(),
                    });
                    self.draft = None;
                    self.notice = None;
                    self.error = None;
                }
            }
            super::chrome::trailing(ui, |ui| {
                create = ui
                    .add_enabled(
                        self.draft.is_none(),
                        super::chrome::primary("Добавить каскад…"),
                    )
                    .clicked();
                reload = ui
                    .button(if self.loaded {
                        "Обновить"
                    } else {
                        "Загрузить"
                    })
                    .clicked();
            });
        });
        if reload {
            self.reload();
            self.changed = self.demo.is_none();
        }
        if create {
            self.draft = Some(Draft::default());
            self.pending = None;
            self.notice = None;
            self.error = None;
        }

        ui.add_space(6.);
        if let Some(error) = &self.error {
            ui.colored_label(crate::chrome::colors().error, error);
        }
        if let Some(notice) = &self.notice {
            ui.colored_label(crate::chrome::colors().good, notice);
        }

        if !self.loaded && self.draft.is_none() {
            Self::table(ui, &[], None);
            ui.weak(
                "Нажмите «Загрузить», чтобы прочитать профили. Новый профиль можно создать без предварительного чтения: таблица появится только при сохранении.",
            );
            return;
        }

        if self.loaded {
            self.list_ui(ui);
        }
        if self.pending.is_some() {
            let modal =
                crate::chrome::modal("cascade-confirm").show(ui.ctx(), |ui| self.pending_ui(ui));
            if modal.should_close() {
                self.pending = None;
            }
        }
        if self.draft.is_some() {
            crate::chrome::modal("cascade-edit").show(ui.ctx(), |ui| {
                ui.set_width(550.);
                if ui.input(|i| i.key_pressed(egui::Key::Escape))
                    && !egui::Popup::is_any_open(ui.ctx())
                {
                    self.draft = None;
                    self.error = None;
                    return;
                }
                self.draft_ui(ui);
                if let Some(err) = &self.error {
                    ui.colored_label(crate::chrome::colors().error, err);
                }
            });
        }
    }

    fn reset(&mut self, path: &Path) {
        self.path = path.to_path_buf();
        self.loaded = false;
        self.rows.clear();
        self.selected = None;
        self.error = None;
        self.notice = None;
        self.draft = None;
        self.pending = None;
    }

    fn reload(&mut self) {
        self.error = None;
        self.notice = None;
        let result = match &self.demo {
            Some(db) => load_on(db),
            None => load(&self.path),
        };
        match result {
            Ok(rows) => {
                self.rows = rows;
                self.loaded = true;
                let keep = self
                    .selected
                    .take()
                    .filter(|id| self.rows.iter().any(|row| &row.id == id));
                self.selected = keep.or_else(|| {
                    self.rows
                        .iter()
                        .find(|row| row.is_active)
                        .or_else(|| self.rows.first())
                        .map(|row| row.id.clone())
                });
            }
            Err(error) => {
                self.rows.clear();
                self.loaded = false;
                self.selected = None;
                self.error = Some(error);
            }
        }
    }

    fn list_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.);
        ui.horizontal_wrapped(|ui| {
            ui.weak(format!("Профилей: {}", self.rows.len()));
            if let Some(active) = self.rows.iter().find(|row| row.is_active) {
                ui.colored_label(
                    crate::chrome::colors().good,
                    format!("Активен: {}", active.name),
                );
            }
        });
        if let Some((id, edit)) = Self::table(ui, &self.rows, self.selected.as_deref()) {
            self.selected = Some(id.clone());
            self.pending = None;
            self.notice = None;
            self.error = None;
            if edit {
                self.draft = self
                    .rows
                    .iter()
                    .find(|row| row.id == id)
                    .map(Draft::from_row);
                return;
            }
        }
        if self.rows.is_empty() {
            return;
        }
        let Some(id) = self.selected.clone() else {
            ui.weak("Выберите профиль, чтобы изменить его или активировать.");
            return;
        };
        let Some(row) = self.rows.iter().find(|row| row.id == id).cloned() else {
            return;
        };

        ui.add_space(10.);
        super::chrome::surface().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(row.name.as_str()).font(super::chrome::bold(ui, 16.)));
                if row.is_active {
                    super::chrome::status_pill(ui, "Активный", super::chrome::StatusKind::Good);
                }
                super::chrome::status_pill(
                    ui,
                    protocol_title(&row.protocol),
                    super::chrome::StatusKind::Muted,
                );
                if !row.country.is_empty() {
                    super::chrome::status_pill(
                        ui,
                        &format!("Страна {}", row.country),
                        super::chrome::StatusKind::Muted,
                    );
                }
                super::chrome::trailing(ui, |ui| {
                    ui.weak(format!("ID {} · {}", row.id, row.updated_at));
                });
            });
            ui.add_space(10.);
            let ping = self.ping.as_ref().filter(|p| p.cascade_id == row.id);
            let node_box = |ui: &mut egui::Ui,
                            title: &str,
                            addr: String,
                            timing: Option<super::network::Timing>,
                            pending: bool| {
                let c = super::chrome::colors();
                let border = match timing {
                    Some(Err(_)) => c.error.gamma_multiply(0.5),
                    _ => c.line,
                };
                egui::Frame::new()
                    .fill(c.inset)
                    .stroke(egui::Stroke::new(1_f32, border))
                    .corner_radius(8)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(title).font(super::chrome::bold(ui, 12.5)));
                            if pending {
                                ui.spinner();
                            } else if let Some(Ok(ms)) = timing {
                                super::chrome::status_pill(
                                    ui,
                                    &format!("{ms} мс"),
                                    super::chrome::StatusKind::Good,
                                );
                            } else if let Some(Err(err)) = timing {
                                super::chrome::status_pill(
                                    ui,
                                    err,
                                    super::chrome::StatusKind::Error,
                                );
                            }
                        });
                        ui.monospace(addr);
                    });
            };
            let pending = ping.is_some_and(|p| p.rx.is_some());
            ui.horizontal_wrapped(|ui| {
                node_box(
                    ui,
                    "Мост (Entry)",
                    format!("{}:{}", dash(&row.entry_host), row.entry_port),
                    ping.and_then(|p| p.entry),
                    pending && !row.entry_host.trim().is_empty(),
                );
                ui.weak("→");
                node_box(
                    ui,
                    "Выход (Exit)",
                    format!("{}:{}", dash(&row.exit_host), row.exit_port),
                    ping.and_then(|p| p.exit),
                    pending && !row.exit_host.trim().is_empty(),
                );
            });
            if let Some(p) = ping.filter(|p| p.rx.is_none()) {
                ui.add_space(6.);
                ui.weak(format!(
                    "TCP-пинг проверен с компьютера {} с назад.",
                    p.started.elapsed().as_secs()
                ));
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            }
        });
    }

    fn draft_ui(&mut self, ui: &mut egui::Ui) {
        let mut save = false;
        let mut cancel = false;
        {
            let Some(draft) = self.draft.as_mut() else {
                return;
            };
            ui.heading("Профиль каскада / сервера");
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height((ui.ctx().screen_rect().height() - 190.).max(130.))
                .show(ui, |ui| {
                    egui::Grid::new("profile_draft")
                        .num_columns(2)
                        .spacing([12., 7.])
                        .show(ui, |ui| {
                            ui.label("Название");
                            ui.add(
                                egui::TextEdit::singleline(&mut draft.name)
                                    .hint_text("Например, Нидерланды")
                                    .desired_width(340.),
                            );
                            ui.end_row();

                            ui.label("Протокол");
                            egui::ComboBox::from_id_salt("profile_protocol")
                                .selected_text(protocol_title(&draft.protocol))
                                .show_ui(ui, |ui| {
                                    for protocol in PROTOCOLS {
                                        ui.selectable_value(
                                            &mut draft.protocol,
                                            protocol.to_owned(),
                                            protocol_title(protocol),
                                        );
                                    }
                                });
                            ui.end_row();

                            ui.label("Мост (Entry host)");
                            ui.add(
                                egui::TextEdit::singleline(&mut draft.entry_host)
                                    .hint_text("Имя или IP без схемы")
                                    .desired_width(340.),
                            );
                            ui.end_row();

                            ui.label("Порт моста");
                            ui.add(
                                egui::TextEdit::singleline(&mut draft.entry_port)
                                    .desired_width(90.),
                            );
                            ui.end_row();

                            ui.label("Выход (Exit host)");
                            ui.add(
                                egui::TextEdit::singleline(&mut draft.exit_host)
                                    .hint_text("Имя или IP без схемы")
                                    .desired_width(340.),
                            );
                            ui.end_row();

                            ui.label("Порт выхода");
                            ui.add(
                                egui::TextEdit::singleline(&mut draft.exit_port).desired_width(90.),
                            );
                            ui.end_row();

                            ui.label("Страна выхода");
                            ui.add(
                                egui::TextEdit::singleline(&mut draft.country)
                                    .hint_text("NL, DE, US или ANY_FOREIGN")
                                    .desired_width(200.),
                            );
                            ui.end_row();
                            ui.label("Шаблон VLESS (опц.)");
                            ui.add_enabled(!draft.extra.reset_template,egui::TextEdit::singleline(&mut *draft.extra.template).password(true).desired_width(340.));
                            ui.end_row();
                            ui.label("Заметки");
                            ui.add_enabled(!draft.extra.reset_notes,egui::TextEdit::multiline(&mut *draft.extra.notes).desired_rows(2).desired_width(340.));
                            ui.end_row();
                        });
                        if draft.id.is_some(){
                            ui.weak("Сохранённые шаблон и заметки скрыты. Оставьте поля пустыми, чтобы сохранить их.");
                            ui.horizontal(|ui|{
                                ui.checkbox(&mut draft.extra.reset_template,"Удалить шаблон");
                                ui.checkbox(&mut draft.extra.reset_notes,"Удалить заметки");
                            });
                        }
                        ui.weak(if self.demo.is_some(){"Демо · используйте только вымышленные значения."}else{"Шаблон и заметки хранятся в SQLite без шифрования."});
                });
            ui.checkbox(&mut draft.active, "Сделать активным каскадом по умолчанию");
            ui.add_space(6.);
            super::chrome::trailing(ui, |ui| {
                if ui.add(crate::chrome::primary("Сохранить")).clicked() {
                    save = true;
                }
                if ui.button("Отмена").clicked() {
                    cancel = true;
                }
            });
        }
        if cancel {
            self.draft = None;
            self.error = None;
            self.notice = None;
            return;
        }
        if save {
            let Some(draft) = self.draft.clone() else {
                return;
            };
            self.save(draft);
        }
    }

    fn write<T>(
        &mut self,
        create: bool,
        op: impl FnOnce(&mut Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        if let Some(db) = &mut self.demo {
            return op(db);
        }
        let result = op(&mut open_write(&self.path, create)?);
        if result.is_ok() {
            self.changed = true;
        }
        result
    }

    fn save(&mut self, draft: Draft) {
        let input = match draft.input() {
            Ok(input) => input,
            Err(error) => {
                self.error = Some(error);
                self.notice = None;
                return;
            }
        };
        if let Err(message) = draft.extra.changes() {
            self.error = Some(message);
            return;
        }
        let created = draft.id.is_none();
        let outcome = self
            .write(created, |db| save_on(db, &draft, &input))
            .map(Some);
        match outcome {
            Ok(target) => {
                self.draft = None;
                self.pending = None;
                self.reload();
                if let Some(id) = target {
                    if self.rows.iter().any(|row| row.id == id) {
                        self.selected = Some(id);
                    }
                }
                self.notice = Some(if created {
                    "Профиль создан.".to_owned()
                } else {
                    "Профиль сохранён.".to_owned()
                });
            }
            Err(error) => {
                self.error = Some(error);
                self.notice = None;
            }
        }
    }

    fn pending_ui(&mut self, ui: &mut egui::Ui) {
        let Some(pending) = self.pending.clone() else {
            return;
        };
        ui.separator();
        match &pending {
            Pending::Activate { id, name, .. } => {
                let other = self
                    .rows
                    .iter()
                    .find(|row| row.is_active && &row.id != id)
                    .map(|row| row.name.clone());
                ui.label(RichText::new(format!("Активировать профиль «{name}»?")).strong());
                if let Some(other) = other {
                    ui.weak(format!(
                        "Текущий активный профиль «{other}» будет отключён."
                    ));
                }
                ui.weak("Активным может быть только один профиль.");
            }
            Pending::Delete { name, .. } => {
                ui.label(RichText::new(format!("Удалить профиль «{name}»?")).strong());
                ui.weak(
                    "Удаление необратимо. Профиль, привязанный к устройствам, удалить нельзя: сначала отвяжите устройства.",
                );
            }
        }
        let mut confirm = false;
        let mut cancel = false;
        super::chrome::trailing(ui, |ui| {
            let button = match &pending {
                Pending::Activate { .. } => super::chrome::primary("Активировать"),
                Pending::Delete { .. } => super::chrome::destructive("Удалить"),
            };
            if ui.add(button).clicked() {
                confirm = true;
            }
            if ui.button("Отмена").clicked() {
                cancel = true;
            }
        });
        if cancel {
            self.pending = None;
            return;
        }
        if !confirm {
            return;
        }
        let result = match &pending {
            Pending::Activate { id, base, .. } => self
                .write(false, |db| activate_on(db, id, base))
                .map(|()| "Профиль активирован.".to_owned()),
            Pending::Delete { id, base, .. } => self
                .write(false, |db| delete_on(db, id, base))
                .map(|()| "Профиль удалён.".to_owned()),
        };
        self.pending = None;
        match result {
            Ok(notice) => {
                self.reload();
                self.notice = Some(notice);
            }
            Err(error) => {
                self.reload();
                self.error = Some(error);
                self.notice = None;
            }
        }
    }
}

fn protocol_title(protocol: &str) -> &str {
    match protocol {
        "vless_cascade" => "VLESS-каскад",
        "http_proxy" => "HTTP-прокси",
        "socks5_proxy" => "SOCKS5-прокси",
        "direct" => "Прямое подключение",
        other => other,
    }
}

fn dash(value: &str) -> &str {
    if value.is_empty() {
        "—"
    } else {
        value
    }
}

fn clean_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("Укажите название профиля.".to_owned());
    }
    if name.chars().count() > 120 {
        return Err("Название профиля длиннее 120 символов.".to_owned());
    }
    if name.chars().any(char::is_control) {
        return Err("Название содержит недопустимые символы.".to_owned());
    }
    Ok(name.to_owned())
}

/// В хостах не должно быть схемы, пути и учётных данных: только имя или IP.
pub(super) fn clean_host(raw: &str) -> Result<String, String> {
    let host = raw.trim();
    if host.is_empty() {
        return Ok(String::new());
    }
    if host.chars().count() > 253 {
        return Err("Адрес хоста длиннее 253 символов.".to_owned());
    }
    if host.chars().any(|c| c.is_control() || c.is_whitespace())
        || host.contains("://")
        || host.contains('@')
        || host.contains('/')
        || host.contains('\\')
        || host.contains('?')
        || host.contains('#')
        || host.contains('=')
    {
        return Err(
            "Хост указывается без схемы, пути и учётных данных: только имя или IP.".to_owned(),
        );
    }
    Ok(host.to_owned())
}

fn parse_port(raw: &str, label: &str) -> Result<i64, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(format!("Укажите {}.", label.to_lowercase()));
    }
    let port: u16 = raw
        .parse()
        .map_err(|_| format!("{label}: укажите число от 1 до 65535."))?;
    if port == 0 {
        return Err(format!("{label}: укажите число от 1 до 65535."));
    }
    Ok(i64::from(port))
}

fn clean_country(raw: &str) -> Result<String, String> {
    let country = raw.trim().to_uppercase();
    if country.is_empty() {
        return Ok(country);
    }
    if country.chars().count() > 32 || country.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("Страна указывается кодом ISO-2 (например, NL) или ANY_FOREIGN.".to_owned());
    }
    Ok(country)
}

fn not_found() -> String {
    "Профиль не найден. Нажмите «Обновить» и повторите.".to_owned()
}

fn stale() -> String {
    "Профиль уже изменён в другом месте. Нажмите «Обновить» и повторите.".to_owned()
}

fn stale_message(conn: &Connection, id: &str) -> String {
    match conn
        .query_row("SELECT 1 FROM cascade_profiles WHERE id = ?1", [id], |_| {
            Ok(())
        })
        .optional()
    {
        Ok(Some(())) => stale(),
        Ok(None) => not_found(),
        Err(error) => db_error(&error),
    }
}

fn db_error(error: &rusqlite::Error) -> String {
    match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
            "База сети занята другим процессом. Повторите попытку.".to_owned()
        }
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
            "Файл базы сети повреждён или не является базой данных SQLite.".to_owned()
        }
        _ => format!("Ошибка базы сети: {error}"),
    }
}

fn has_table(conn: &Connection, table: &str) -> Result<bool, String> {
    let found = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |_| Ok(()),
        )
        .optional()
        .map_err(|error| db_error(&error))?;
    Ok(found.is_some())
}

fn open_read(path: &Path) -> Result<Connection, String> {
    if path.as_os_str().is_empty() {
        return Err("Укажите путь к базе сети.".to_owned());
    }
    if !path.is_file() {
        return Err(format!("Файл базы сети не найден: {}", path.display()));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| db_error(&error))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| db_error(&error))?;
    Ok(conn)
}

fn open_write(path: &Path, create: bool) -> Result<Connection, String> {
    if path.as_os_str().is_empty() {
        return Err("Укажите путь к базе сети.".to_owned());
    }
    if !create && !path.is_file() {
        return Err(format!("Файл базы сети не найден: {}", path.display()));
    }
    if create {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("Не удалось создать папку базы сети: {error}"))?;
            }
        }
    }
    let conn = Connection::open(path).map_err(|error| db_error(&error))?;
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| db_error(&error))?;
    Ok(conn)
}

/// Читает только безопасные поля. `vless_template`, `notes` и привязки
/// устройств в запрос не попадают.
fn load(path: &Path) -> Result<Vec<Row>, String> {
    load_on(&open_read(path)?)
}
fn load_on(conn: &Connection) -> Result<Vec<Row>, String> {
    if !has_table(conn, TABLE)? {
        return Ok(Vec::new());
    }
    let mut statement = conn
        .prepare(
            "SELECT id, name, protocol, entry_host, entry_port, exit_host, exit_port,
                    expected_country, is_active, updated_at
               FROM cascade_profiles
              ORDER BY is_active DESC, name COLLATE NOCASE, id",
        )
        .map_err(|error| db_error(&error))?;
    let rows = statement
        .query_map([], |row| {
            Ok(Row {
                id: row.get(0)?,
                name: row.get(1)?,
                protocol: row.get(2)?,
                entry_host: row.get(3)?,
                entry_port: row.get(4)?,
                exit_host: row.get(5)?,
                exit_port: row.get(6)?,
                country: row.get(7)?,
                is_active: row.get::<_, i64>(8)? != 0,
                updated_at: row.get(9)?,
            })
        })
        .map_err(|error| db_error(&error))?;
    let mut collected = Vec::new();
    for row in rows {
        collected.push(row.map_err(|error| db_error(&error))?);
    }
    Ok(collected)
}

#[cfg(test)]
fn create(path: &Path, input: &Input) -> Result<String, String> {
    save_on(&mut open_write(path, true)?, &Draft::default(), input)
}

#[cfg(test)]
fn update(path: &Path, id: &str, base: &str, input: &Input) -> Result<(), String> {
    let row = load(path)?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(not_found)?;
    let mut draft = Draft::from_row(&row);
    draft.base = base.into();
    save_on(&mut open_write(path, false)?, &draft, input).map(drop)
}

fn save_on(conn: &mut Connection, draft: &Draft, input: &Input) -> Result<String, String> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| db_error(&e))?;
    let id = if let Some(id) = &draft.id {
        update_row(&tx, id, &draft.base, input)?;
        id.clone()
    } else {
        insert_row(&tx, input)?
    };
    if draft.active {
        deactivate_others(&tx, &id)?;
    }
    let (template, notes) = draft.extra.changes()?;
    let count = tx
        .execute(
            "UPDATE cascade_profiles SET is_active=?1,vless_template=COALESCE(?3,vless_template),notes=COALESCE(?4,notes) WHERE id=?2",
            rusqlite::params![draft.active, &id,template,notes],
        )
        .map_err(|e| db_error(&e))?;
    if count != 1 {
        return Err(stale());
    }
    tx.commit().map_err(|e| db_error(&e))?;
    Ok(id)
}

fn deactivate_others(tx: &Transaction<'_>, id: &str) -> Result<(), String> {
    let mut q = tx
        .prepare("SELECT id,updated_at FROM cascade_profiles WHERE is_active<>0 AND id<>?1")
        .map_err(|e| db_error(&e))?;
    let rows = q
        .query_map([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(|e| db_error(&e))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| db_error(&e))?;
    for (other, stamp) in rows {
        let n = tx
            .execute(
                "UPDATE cascade_profiles SET is_active=0,updated_at=?1 WHERE id=?2",
                rusqlite::params![stamp_after(&stamp), other],
            )
            .map_err(|e| db_error(&e))?;
        if n != 1 {
            return Err(stale());
        }
    }
    Ok(())
}

fn insert_row(tx: &Transaction<'_>, input: &Input) -> Result<String, String> {
    tx.execute(CREATE_TABLE, [])
        .map_err(|error| db_error(&error))?;
    let id = unique_id(tx)?;
    let updated_at = utc_now();
    tx.execute(
        "INSERT INTO cascade_profiles (
             id, name, protocol, entry_host, entry_port, exit_host, exit_port,
             expected_country, vless_template, notes, is_active, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '', '', 0, ?9)",
        rusqlite::params![
            id.as_str(),
            input.name.as_str(),
            input.protocol.as_str(),
            input.entry_host.as_str(),
            input.entry_port,
            input.exit_host.as_str(),
            input.exit_port,
            input.country.as_str(),
            updated_at.as_str()
        ],
    )
    .map_err(|error| db_error(&error))?;
    Ok(id)
}

/// Обновляет только безопасные поля и не трогает `is_active`,
/// `vless_template` и `notes`.
fn update_row(tx: &Transaction<'_>, id: &str, base: &str, input: &Input) -> Result<(), String> {
    if !has_table(&tx, TABLE)? {
        return Err(not_found());
    }
    let updated_at = stamp_after(base);
    let changed = tx
        .execute(
            "UPDATE cascade_profiles
                SET name = ?1, protocol = ?2, entry_host = ?3, entry_port = ?4,
                    exit_host = ?5, exit_port = ?6, expected_country = ?7, updated_at = ?8
              WHERE id = ?9 AND updated_at = ?10",
            rusqlite::params![
                input.name.as_str(),
                input.protocol.as_str(),
                input.entry_host.as_str(),
                input.entry_port,
                input.exit_host.as_str(),
                input.exit_port,
                input.country.as_str(),
                updated_at.as_str(),
                id,
                base
            ],
        )
        .map_err(|error| db_error(&error))?;
    if changed == 0 {
        return Err(stale_message(&tx, id));
    }
    Ok(())
}

/// Активирует профиль и снимает активность с остальных в одной транзакции.
#[cfg(test)]
fn activate(path: &Path, id: &str, base: &str) -> Result<(), String> {
    activate_on(&mut open_write(path, false)?, id, base)
}
fn activate_on(conn: &mut Connection, id: &str, base: &str) -> Result<(), String> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| db_error(&error))?;
    if !has_table(&tx, TABLE)? {
        return Err(not_found());
    }
    deactivate_others(&tx, id)?;
    let updated_at = stamp_after(base);
    let changed = tx
        .execute(
            "UPDATE cascade_profiles
                SET is_active = 1, updated_at = ?1
              WHERE id = ?2 AND updated_at = ?3",
            rusqlite::params![updated_at.as_str(), id, base],
        )
        .map_err(|error| db_error(&error))?;
    if changed == 0 {
        return Err(stale_message(&tx, id));
    }
    let others: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM cascade_profiles WHERE is_active <> 0 AND id <> ?1",
            [id],
            |row| row.get(0),
        )
        .map_err(|error| db_error(&error))?;
    let active: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM cascade_profiles WHERE is_active <> 0",
            [],
            |row| row.get(0),
        )
        .map_err(|error| db_error(&error))?;
    if others != 0 || active != 1 {
        return Err(
            "Не удалось сохранить единственный активный профиль. Повторите попытку.".to_owned(),
        );
    }
    tx.commit().map_err(|error| db_error(&error))
}

/// Удаляет только профиль без привязок к устройствам и только если
/// `updated_at` не изменился.
#[cfg(test)]
fn delete(path: &Path, id: &str, base: &str) -> Result<(), String> {
    delete_on(&mut open_write(path, false)?, id, base)
}
fn delete_on(conn: &mut Connection, id: &str, base: &str) -> Result<(), String> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| db_error(&error))?;
    if !has_table(&tx, TABLE)? {
        return Err(not_found());
    }
    let current: Option<String> = tx
        .query_row(
            "SELECT updated_at FROM cascade_profiles WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| db_error(&error))?;
    match current {
        None => return Err(not_found()),
        Some(stamp) if stamp != base => return Err(stale()),
        Some(_) => {}
    }
    if bound(&tx, id)? {
        return Err(
            "Профиль привязан к устройствам. Сначала отвяжите устройства, затем удалите профиль."
                .to_owned(),
        );
    }
    let changed = tx
        .execute(
            "DELETE FROM cascade_profiles WHERE id = ?1 AND updated_at = ?2",
            rusqlite::params![id, base],
        )
        .map_err(|error| db_error(&error))?;
    if changed != 1 {
        return Err(stale());
    }
    tx.commit().map_err(|error| db_error(&error))
}

/// Проверяет только факт привязки: поля привязок не читаются и не меняются.
fn bound(conn: &Connection, id: &str) -> Result<bool, String> {
    if !has_table(conn, "phone_bindings")? {
        return Ok(false);
    }
    let found = conn
        .query_row(
            "SELECT 1 FROM phone_bindings WHERE cascade_id = ?1 LIMIT 1",
            [id],
            |_| Ok(()),
        )
        .optional()
        .map_err(|error| db_error(&error))?;
    Ok(found.is_some())
}

fn unique_id(tx: &Transaction<'_>) -> Result<String, String> {
    for _ in 0..8 {
        let id = new_id();
        let taken = tx
            .query_row(
                "SELECT 1 FROM cascade_profiles WHERE id = ?1",
                [id.as_str()],
                |_| Ok(()),
            )
            .optional()
            .map_err(|error| db_error(&error))?;
        if taken.is_none() {
            return Ok(id);
        }
    }
    Err("Не удалось создать идентификатор профиля. Повторите попытку.".to_owned())
}

fn new_id() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut value = nanos
        ^ SEQUENCE
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15);
    value ^= value >> 30;
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^= value >> 31;
    format!("{:012x}", value & 0xffff_ffff_ffff)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

pub(super) fn utc_now() -> String {
    format_utc(now_secs())
}

fn format_utc(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rem = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+00:00",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + if month <= 2 { 1 } else { 0 };
    (year, month as u32, day as u32)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

fn parse_utc(stamp: &str) -> Option<u64> {
    if stamp.len() < 19 {
        return None;
    }
    let year: i64 = stamp.get(0..4)?.parse().ok()?;
    let month: u32 = stamp.get(5..7)?.parse().ok()?;
    let day: u32 = stamp.get(8..10)?.parse().ok()?;
    let hour: u64 = stamp.get(11..13)?.parse().ok()?;
    let minute: u64 = stamp.get(14..16)?.parse().ok()?;
    let second: u64 = stamp.get(17..19)?.parse().ok()?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day)?;
    Some(days as u64 * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Новый `updated_at` строго больше прежнего, даже если запись идёт в ту же
/// секунду. Это делает проверку устаревшей записи надёжной.
pub(super) fn stamp_after(base: &str) -> String {
    let now = now_secs();
    let seconds = match parse_utc(base) {
        Some(base_seconds) if base_seconds >= now => base_seconds.saturating_add(1),
        _ => now,
    };
    let stamp = format_utc(seconds);
    if stamp == base {
        format_utc(seconds.saturating_add(1))
    } else {
        stamp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const PHONE_BINDINGS: &str = "
        CREATE TABLE phone_bindings (
            serial TEXT PRIMARY KEY,
            slot_name TEXT NOT NULL,
            mode TEXT NOT NULL,
            cascade_id TEXT NOT NULL,
            endpoint TEXT NOT NULL,
            vless_uri TEXT NOT NULL,
            expected_country TEXT NOT NULL,
            rotation_url TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )";

    #[test]
    fn extra_update_preserves_unedited_fields_and_checks_revision() {
        let (_dir, path) = fixture();
        let row = load(&path).unwrap().remove(0);
        let mut draft = Draft::from_row(&row);
        draft.extra.notes.push_str("updated");
        let mut conn = open_write(&path, false).unwrap();
        save_on(&mut conn, &draft, &draft.input().unwrap()).unwrap();
        assert!(save_on(&mut conn, &draft, &draft.input().unwrap()).is_err());
        let db = open_read(&path).unwrap();
        let read = || {
            db.query_row(
                "SELECT vless_template, notes FROM cascade_profiles",
                [],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .unwrap()
        };
        assert_eq!(read(), ("vless://SECRET-TEMPLATE".into(), "updated".into()));
        let mut draft = Draft::from_row(&load(&path).unwrap()[0]);
        draft.extra.reset_template = true;
        save_on(&mut conn, &draft, &draft.input().unwrap()).unwrap();
        assert_eq!(read(), ("".into(), "updated".into()));
    }

    fn input(name: &str) -> Input {
        Input {
            name: name.to_owned(),
            protocol: "vless_cascade".to_owned(),
            entry_host: "entry.example".to_owned(),
            entry_port: 443,
            exit_host: "exit.example".to_owned(),
            exit_port: 8443,
            country: "NL".to_owned(),
        }
    }

    fn insert(conn: &Connection, id: &str, name: &str, active: bool, stamp: &str) {
        conn.execute(
            "INSERT INTO cascade_profiles (
                 id, name, protocol, entry_host, entry_port, exit_host, exit_port,
                 expected_country, vless_template, notes, is_active, updated_at
             ) VALUES (?1, ?2, 'vless_cascade', 'entry.example', 443,
                       'exit.example', 8443, 'NL', 'vless://SECRET-TEMPLATE',
                       'SECRET-NOTE', ?3, ?4)",
            rusqlite::params![id, name, if active { 1_i64 } else { 0 }, stamp],
        )
        .unwrap();
    }

    fn fixture() -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("network-module.sqlite3");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(&format!("{CREATE_TABLE}; {PHONE_BINDINGS};"))
            .unwrap();
        insert(
            &conn,
            "nl-1",
            "Нидерланды",
            true,
            "2026-12-16T10:00:00+00:00",
        );
        conn.execute(
            "INSERT INTO phone_bindings VALUES (
                 'R58M123456A', 'phone-01', 'vless_cascade', 'nl-1',
                 'user:SECRET@entry.example:443', 'vless://SECRET-URI', 'NL',
                 'https://SECRET-ROTATION', '2026-12-16T10:01:00+00:00')",
            [],
        )
        .unwrap();
        (dir, path)
    }

    #[test]
    fn create_initializes_only_profiles_table_with_empty_secret_defaults() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("network-module.sqlite3");
        assert!(!path.exists());

        let id = create(&path, &input("Первый")).unwrap();
        assert!(path.exists());
        assert_eq!(id.len(), 12);

        let rows = load(&path).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
        assert_eq!(rows[0].name, "Первый");
        assert_eq!(rows[0].protocol, "vless_cascade");
        assert_eq!(rows[0].entry_port, 443);
        assert_eq!(rows[0].exit_port, 8443);
        assert_eq!(rows[0].country, "NL");
        assert!(!rows[0].is_active);

        let conn = Connection::open(&path).unwrap();
        let (template, notes): (String, String) = conn
            .query_row(
                "SELECT vless_template, notes FROM cascade_profiles",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(template, "");
        assert_eq!(notes, "");
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                  WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 1, "создаётся только cascade_profiles");
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 0, "версия схемы Desktop не подменяется");
    }

    #[test]
    fn double_click_selects_the_profile_for_edit_without_writing() {
        let (_dir, path) = fixture();
        let rows = load(&path).unwrap();
        let before = std::fs::read(&path).unwrap();
        let ctx = egui::Context::default();
        let draw = |events: Vec<egui::Event>| {
            let mut selected = None;
            let out = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        selected = Profiles::table(ui, &rows, None);
                    });
                },
            );
            let point = out.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == rows[0].name => {
                    Some(t.pos + egui::vec2(4., 5.))
                }
                _ => None,
            });
            (point, selected)
        };
        draw(vec![]);
        let pos = draw(vec![]).0.unwrap();
        for double in [false, true] {
            let event = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            draw(vec![egui::Event::PointerMoved(pos), event(true)]);
            assert_eq!(
                draw(vec![event(false)]).1,
                Some((rows[0].id.clone(), double))
            );
        }
        assert_eq!(before, std::fs::read(path).unwrap());
    }

    #[test]
    fn load_missing_file_does_not_create_it() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("missing.sqlite3");
        assert!(load(&path).is_err());
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn load_reads_safe_fields_only_and_does_not_modify_file() {
        let (_dir, path) = fixture();
        let before = std::fs::read(&path).unwrap();
        let rows = load(&path).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Нидерланды");
        assert!(rows[0].is_active);
        assert_eq!(rows[0].updated_at, "2026-12-16T10:00:00+00:00");

        let dump = format!("{rows:?}");
        assert!(!dump.contains("SECRET"), "в снимок попали секреты: {dump}");
        assert!(!dump.contains("vless://"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn update_changes_safe_fields_and_preserves_secrets_and_activation() {
        let (_dir, path) = fixture();
        let base = load(&path).unwrap()[0].updated_at.clone();
        let mut changed = input("Новое имя");
        changed.protocol = "socks5_proxy".to_owned();
        changed.entry_host = "entry2.example".to_owned();
        changed.entry_port = 1080;
        changed.exit_host = "exit2.example".to_owned();
        changed.exit_port = 1081;
        changed.country = "DE".to_owned();

        update(&path, "nl-1", &base, &changed).unwrap();

        let rows = load(&path).unwrap();
        let row = &rows[0];
        assert_eq!(row.name, "Новое имя");
        assert_eq!(row.protocol, "socks5_proxy");
        assert_eq!(row.entry_host, "entry2.example");
        assert_eq!(row.entry_port, 1080);
        assert_eq!(row.exit_host, "exit2.example");
        assert_eq!(row.exit_port, 1081);
        assert_eq!(row.country, "DE");
        assert!(row.is_active, "активность при правке не меняется");
        assert!(row.updated_at > base);

        let conn = Connection::open(&path).unwrap();
        let (template, notes, active): (String, String, i64) = conn
            .query_row(
                "SELECT vless_template, notes, is_active FROM cascade_profiles
                  WHERE id = 'nl-1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(template, "vless://SECRET-TEMPLATE");
        assert_eq!(notes, "SECRET-NOTE");
        assert_eq!(active, 1);
    }

    #[test]
    fn stale_update_is_rejected_without_writes() {
        let (_dir, path) = fixture();
        let base = load(&path).unwrap()[0].updated_at.clone();
        update(&path, "nl-1", &base, &input("Первое")).unwrap();

        let error = update(&path, "nl-1", &base, &input("Второе")).unwrap_err();
        assert!(error.contains("изменён"), "{error}");
        assert_eq!(load(&path).unwrap()[0].name, "Первое");
    }

    #[test]
    fn update_missing_profile_reports_stale_without_creating_it() {
        let (_dir, path) = fixture();
        let error = update(&path, "gone", "2026-12-16T10:00:00+00:00", &input("Нет")).unwrap_err();
        assert!(error.contains("не найден"), "{error}");
        assert_eq!(load(&path).unwrap().len(), 1);
    }

    #[test]
    fn activate_keeps_single_active_profile_and_rolls_back_stale_attempt() {
        let (_dir, path) = fixture();
        create(&path, &input("Второй")).unwrap();
        let second = load(&path)
            .unwrap()
            .into_iter()
            .find(|row| row.name == "Второй")
            .unwrap();

        activate(&path, &second.id, &second.updated_at).unwrap();
        let rows = load(&path).unwrap();
        assert_eq!(rows.iter().filter(|row| row.is_active).count(), 1);
        assert_eq!(rows.iter().find(|row| row.is_active).unwrap().id, second.id);
        assert!(!rows.iter().find(|row| row.id == "nl-1").unwrap().is_active);

        let error = activate(&path, "nl-1", "2000-01-01T00:00:00+00:00").unwrap_err();
        assert!(error.contains("изменён"), "{error}");
        let rows = load(&path).unwrap();
        assert_eq!(
            rows.iter().filter(|row| row.is_active).count(),
            1,
            "неудачная активация не должна снимать активность"
        );
        assert_eq!(rows.iter().find(|row| row.is_active).unwrap().id, second.id);
    }

    #[test]
    fn delete_requires_unbound_profile_and_fresh_stamp() {
        let (_dir, path) = fixture();
        let base = load(&path).unwrap()[0].updated_at.clone();

        let error = delete(&path, "nl-1", &base).unwrap_err();
        assert!(error.contains("привязан"), "{error}");
        assert_eq!(load(&path).unwrap().len(), 1);

        let conn = Connection::open(&path).unwrap();
        conn.execute("DELETE FROM phone_bindings", []).unwrap();
        drop(conn);

        let error = delete(&path, "nl-1", "2000-01-01T00:00:00+00:00").unwrap_err();
        assert!(error.contains("изменён"), "{error}");
        assert_eq!(load(&path).unwrap().len(), 1);

        delete(&path, "nl-1", &base).unwrap();
        assert!(load(&path).unwrap().is_empty());
    }

    #[test]
    fn hosts_with_credentials_and_bad_ports_are_rejected() {
        for host in [
            "user:pass@host.example",
            "https://host.example",
            "host.example/path",
            "host example",
            "host.example?query=1",
        ] {
            let mut draft = Draft {
                name: "Тест".to_owned(),
                ..Draft::default()
            };
            draft.entry_host = host.to_owned();
            let error = draft.input().unwrap_err();
            assert!(error.contains("Хост"), "{host}: {error}");
        }

        let draft = Draft {
            name: "Тест".to_owned(),
            entry_host: "[2001:db8::1]".to_owned(),
            ..Draft::default()
        };
        assert!(draft.input().is_ok(), "IPv6-литерал допустим");

        let mut draft = Draft {
            name: "  Тест  ".to_owned(),
            country: " de ".to_owned(),
            entry_host: " entry.example ".to_owned(),
            ..Draft::default()
        };
        let cleaned = draft.input().unwrap();
        assert_eq!(cleaned.name, "Тест");
        assert_eq!(cleaned.country, "DE");
        assert_eq!(cleaned.entry_host, "entry.example");
        assert_eq!(cleaned.protocol, "vless_cascade");

        draft.protocol = "неизвестный".to_owned();
        assert_eq!(draft.input().unwrap().protocol, "vless_cascade");
        draft.entry_port = "70000".to_owned();
        assert!(draft.input().is_err());
        draft.entry_port = "0".to_owned();
        assert!(draft.input().is_err());
        draft.entry_port = "443".to_owned();
        draft.exit_port = "  ".to_owned();
        assert_eq!(draft.input().unwrap().exit_port, 8443);
        draft.exit_port = "8443".to_owned();
        draft.name = "  ".to_owned();
        assert!(draft.input().is_err());
    }

    #[test]
    fn invalid_draft_does_not_touch_database() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("network-module.sqlite3");
        let mut profiles = Profiles {
            path: path.clone(),
            ..Profiles::default()
        };
        profiles.draft = Some(Draft {
            name: "Тест".to_owned(),
            entry_host: "user:pass@host".to_owned(),
            ..Draft::default()
        });
        let draft = profiles.draft.clone().unwrap();
        profiles.save(draft);
        assert!(profiles.error.is_some());
        assert!(!path.exists(), "ошибочная форма не создаёт базу");
    }

    #[test]
    fn create_adds_profiles_table_to_existing_database_only_on_save() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("network-module.sqlite3");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(PHONE_BINDINGS).unwrap();
        drop(conn);

        assert!(load(&path).unwrap().is_empty());
        let conn = Connection::open(&path).unwrap();
        let before: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [TABLE],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(before, 0, "чтение не создаёт таблицу");
        drop(conn);

        create(&path, &input("Новый")).unwrap();
        let conn = Connection::open(&path).unwrap();
        let bindings: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'phone_bindings'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(bindings, 1, "чужая таблица остаётся на месте");
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 0);
    }

    #[test]
    fn timestamps_are_utc_and_strictly_increase() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00+00:00");
        assert_eq!(format_utc(1_700_000_000), "2023-11-14T22:13:20+00:00");
        assert_eq!(parse_utc("2023-11-14T22:13:20+00:00"), Some(1_700_000_000));
        let base = format_utc(now_secs());
        let next = stamp_after(&base);
        assert!(next > base, "{next} должен быть больше {base}");
    }

    #[test]
    fn identifiers_are_twelve_hex_characters_and_unique() {
        let first = new_id();
        let second = new_id();
        assert_eq!(first.len(), 12);
        assert_eq!(second.len(), 12);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(second.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }
}

#[test]
fn demo_profile_switch_invalidates_old_editor_and_never_opens_disk() {
    let dir = tempfile::tempdir().unwrap();
    let mut profiles = Profiles {
        demo: Some(Connection::open_in_memory().unwrap()),
        path: dir.path().join("unused.sqlite3"),
        ..Default::default()
    };
    let active = |name: &str| Draft {
        active: true,
        name: name.into(),
        entry_port: "".into(),
        exit_port: " ".into(),
        ..Default::default()
    };
    profiles.save(active("Первый"));
    let stale = Draft::from_row(&profiles.rows[0]);
    assert_eq!(profiles.demo_active(), Some("Первый"));
    assert_eq!(
        (profiles.rows[0].entry_port, profiles.rows[0].exit_port),
        (443, 8443)
    );
    profiles.save(active("Второй"));
    assert_eq!(profiles.demo_active(), Some("Второй"));
    profiles.save(stale);
    assert!(profiles.error.is_some());
    profiles.reload();
    assert_eq!(profiles.demo_active(), Some("Второй"));
    assert_eq!(profiles.rows.iter().filter(|r| r.is_active).count(), 1);
    let mut off = Draft::from_row(&profiles.rows[0]);
    off.active = false;
    profiles.save(off);
    assert!(profiles.demo_active().is_none());
    let row = profiles.rows[0].clone();
    profiles
        .write(false, |db| activate_on(db, &row.id, &row.updated_at))
        .unwrap();
    profiles.reload();
    assert_eq!(profiles.demo_active(), Some(row.name.as_str()));
    let updated = profiles.rows[0].clone();
    profiles
        .write(false, |db| delete_on(db, &updated.id, &updated.updated_at))
        .unwrap();
    profiles.reload();
    assert_eq!(profiles.rows.len(), 1);
    assert!(!profiles.changed && !profiles.path.exists());
}

#[test]
fn profile_activation_failure_rolls_back_insert_and_active_flag() {
    let mut db = Connection::open_in_memory().unwrap();
    let mut draft = Draft {
        name: "A".into(),
        active: true,
        ..Default::default()
    };
    save_on(&mut db, &draft, &draft.input().unwrap()).unwrap();
    let before = load_on(&db).unwrap();
    db.execute_batch("CREATE TRIGGER reject_active BEFORE UPDATE OF is_active ON cascade_profiles WHEN NEW.is_active=1 BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    draft.name = "B".into();
    assert!(save_on(&mut db, &draft, &draft.input().unwrap()).is_err());
    let after = load_on(&db).unwrap();
    assert_eq!(after.len(), 1);
    assert!(after[0].is_active);
    assert_eq!(before[0].updated_at, after[0].updated_at);
}
