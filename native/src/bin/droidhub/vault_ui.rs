//! Редактор зашифрованного хранилища DroidHub для нативного интерфейса.
//!
//! Список записей читается при открытии раздела. Полная запись
//! открывается по выбору строки. Пароль и прокси показываются в
//! маскированном виде, а все поля очищаются через `zeroize` при
//! сохранении, удалении и закрытии раздела.

use droidhub_core::vault::{self, DemoVault};
use eframe::egui::{self, RichText};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::path::Path;

#[derive(Clone, Copy)]
pub(super) enum Store<'a> {
    Disk(&'a Path),
    Demo(&'a RefCell<DemoVault>),
}
use zeroize::{Zeroize, Zeroizing};

/// Папки хранилища: ключ в файле и подпись в интерфейсе.
const FOLDERS: [(&str, &str); 5] = [
    ("youtube", "YouTube"),
    ("tiktok", "TikTok"),
    ("instagram", "Instagram"),
    ("google", "Google"),
    ("proxy", "Прокси"),
];

const MAX_LIST_HEIGHT: f32 = 360.0;

struct Entry {
    id: String,
    title: String,
    search_title: Zeroizing<String>,
    folder: usize,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.id.zeroize();
        self.title.zeroize();
    }
}

#[derive(Default, Copy, Clone, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Accounts,
    Folder(usize),
}
impl Filter {
    fn default_folder(self) -> usize {
        match self {
            Self::Folder(i) => i,
            _ => 0,
        }
    }
    fn matches(self, entry: &Entry, query: &str) -> bool {
        let included = match self {
            Self::All => true,
            Self::Accounts => FOLDERS[entry.folder].0 != "proxy",
            Self::Folder(i) => entry.folder == i,
        };
        included && (query.is_empty() || entry.search_title.contains(query))
    }
}
fn row_destination(index: usize, len: usize, page: usize, key: egui::Key) -> usize {
    use egui::Key::*;
    let last = len.saturating_sub(1);
    match key {
        ArrowDown => index.saturating_add(1).min(last),
        ArrowUp => index.saturating_sub(1),
        PageDown => index.saturating_add(page.max(1)).min(last),
        PageUp => index.saturating_sub(page.max(1)),
        Home => 0,
        End => last,
        _ => index,
    }
}

fn folder_counts(entries: &[Entry]) -> [usize; FOLDERS.len()] {
    let mut counts = [0; FOLDERS.len()];
    for entry in entries {
        counts[entry.folder] += 1;
    }
    counts
}

/// Открытая запись: ID и версия для сохранения и удаления.
struct Current {
    id: String,
    revision: u64,
}

enum Action {
    Reload,
    Select(String),
    Navigate(String),
    Edit(String),
    New,
    Folder(usize),
    Save,
    Delete,
    CancelDelete,
    Clear,
    CopyId(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Leave {
    Page(usize),
    Quit,
}

#[derive(Default)]
pub struct Editor {
    initialized: bool,
    accounts_collapsed: bool,
    focus_title: bool,
    scroll_to_current: bool,
    focus_row: bool,
    previous_selection: Option<String>,
    editing: bool,
    entries: Vec<Entry>,
    loaded: bool,
    query: Zeroizing<String>,
    filter: Filter,
    dirty: bool,
    pending: Option<Action>,
    leave: Option<Leave>,
    generation: u64,
    current: Option<Current>,
    folder: usize,
    title: Zeroizing<String>,
    login: Zeroizing<String>,
    password: Zeroizing<String>,
    recovery_email: Zeroizing<String>,
    profile_url: Zeroizing<String>,
    proxy_url: Zeroizing<String>,
    notes: Zeroizing<String>,
    reveal_password: bool,
    reveal_proxy: bool,
    confirm_delete: bool,
    message: Option<(bool, String)>,
}

fn private_field(
    ui: &mut egui::Ui,
    generation: u64,
    value: &mut String,
    revealed: bool,
    width: f32,
) -> bool {
    let id = ui.make_persistent_id(("vault-private", generation));
    // egui masks the clipboard but Cut still removes the selected text.
    if !revealed && ui.memory(|m| m.has_focus(id)) {
        ui.input_mut(|input| {
            input
                .events
                .retain(|event| !matches!(event, egui::Event::Copy | egui::Event::Cut))
        });
    }
    ui.add(
        egui::TextEdit::singleline(value)
            .id(id)
            .password(!revealed)
            .margin(egui::Margin::symmetric(8, 5))
            .desired_width(width),
    )
    .changed()
}

impl Editor {
    fn mask(&mut self) {
        self.reveal_password = false;
        self.reveal_proxy = false;
        self.confirm_delete = false;
    }

    fn request_leave(&mut self, page: &mut usize, quit: bool) {
        if !self.dirty || (*page == 3 && !quit) {
            return;
        }
        self.mask();
        self.pending = None;
        self.leave = Some(if quit {
            Leave::Quit
        } else {
            Leave::Page(*page)
        });
        *page = 3;
    }

    fn finish_leave(&mut self, page: &mut usize, discard: bool) -> bool {
        let Some(destination) = self.leave.take() else {
            return false;
        };
        if !discard {
            return false;
        }
        self.clear_form();
        match destination {
            Leave::Page(target) => {
                *page = target;
                false
            }
            Leave::Quit => true,
        }
    }

    pub(super) fn guard_navigation(&mut self, ctx: &egui::Context, page: &mut usize) {
        if !ctx.input(|i| i.focused) {
            self.mask();
        }
        let close = ctx.input(|i| i.viewport().close_requested());
        if close && self.dirty {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        self.request_leave(page, close);
        if self.leave.is_none() {
            return;
        }
        let modal = crate::chrome::modal("vault-leave").show(ctx, |ui| {
            ui.set_width(380.);
            ui.label(
                RichText::new("В Хранилище есть несохранённые изменения")
                    .font(crate::chrome::bold(ui, 16.5)),
            );
            ui.add_space(6.);
            ui.label("Если продолжить, изменения записи будут потеряны.");
            ui.add_space(10.);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(crate::chrome::destructive("Отменить изменения"))
                    .clicked()
                {
                    return Some(true);
                }
                if ui
                    .add(crate::chrome::primary("Вернуться к редактированию"))
                    .clicked()
                {
                    return Some(false);
                }
                None
            })
            .inner
        });
        if let Some(discard) = modal
            .inner
            .or_else(|| modal.should_close().then_some(false))
        {
            if self.finish_leave(page, discard) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint();
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, store: Store<'_>) {
        if self.leave.is_some() {
            return;
        }
        let escape =
            ui.input(|i| i.key_pressed(egui::Key::Escape)) && !egui::Popup::is_any_open(ui.ctx());
        if escape && self.pending.is_some() {
            self.pending = None;
            return;
        }
        if escape && self.confirm_delete {
            self.confirm_delete = false;
            return;
        }
        if escape && self.editing {
            let action = self.cancel_action();
            self.apply(action, store, ui.ctx());
            return;
        }
        if self.pending.is_some() {
            crate::chrome::modal("vault-discard").show(ui.ctx(), |ui| {
                ui.set_width(380.);
                ui.label(
                    RichText::new("Отменить несохранённые изменения?")
                        .font(crate::chrome::bold(ui, 16.5)),
                );
                ui.add_space(10.);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(crate::chrome::destructive("Отменить изменения"))
                        .clicked()
                    {
                        let action = self.pending.take().unwrap();
                        self.clear_form();
                        self.apply(action, store, ui.ctx());
                    } else if ui
                        .add(crate::chrome::primary("Вернуться к редактированию"))
                        .clicked()
                    {
                        self.pending = None;
                    }
                });
            });
            return;
        }
        if !self.initialized {
            self.initialized = true;
            if !self.loaded {
                self.filter = Filter::Folder(FOLDERS.len() - 1);
                self.folder = self.filter.default_folder();
                if let Err(e) = self.reload(store) {
                    self.message = Some((true, e));
                }
            }
        }
        self.browser(ui, Some(store));
    }
    pub(super) fn preview(&mut self, ui: &mut egui::Ui) {
        if !self.initialized {
            self.initialized = true;
            self.filter = Filter::Folder(FOLDERS.len() - 1);
        }
        self.browser(ui, None);
    }
    fn browser(&mut self, ui: &mut egui::Ui, store: Option<Store<'_>>) {
        let mut action = None;
        super::chrome::toolbar(ui, |ui| {
            ui.label(RichText::new("Хранилище").font(super::chrome::bold(ui, 19.)));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_create =
                    store.is_some() && self.loaded && matches!(self.filter, Filter::Folder(_));
                if ui
                    .add_enabled(
                        can_create,
                        crate::chrome::primary_if(can_create, "Новая запись"),
                    )
                    .clicked()
                {
                    action = Some(Action::New);
                }
                if store.is_some()
                    && ui
                        .button(if self.loaded {
                            "Обновить"
                        } else {
                            "Повторить загрузку"
                        })
                        .clicked()
                {
                    action = Some(Action::Reload);
                }
            });
        });
        if matches!(store, Some(Store::Demo(_))) {
            ui.weak("Демо · используйте только вымышленные данные. Записи исчезнут при закрытии приложения.");
        }
        ui.add_space(10.);
        ui.spacing_mut().item_spacing.x = 10.;
        let width = ui.available_width();
        let height = (ui.available_height() - 28.).max(320.);
        let panel = egui::Frame::new()
            .fill(crate::chrome::colors().surface)
            .stroke(egui::Stroke::new(1_f32, crate::chrome::colors().line))
            .inner_margin(12)
            .corner_radius(10);
        let mut filter = self.filter;
        let folder_row = |ui: &mut egui::Ui,
                          current: &mut Filter,
                          value: Filter,
                          label: &str,
                          count: Option<usize>,
                          indent: f32|
         -> egui::Response {
            let active = *current == value;
            let (rect, resp) =
                ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.), egui::Sense::click());
            if active || resp.hovered() {
                ui.painter().rect_filled(
                    rect,
                    6.,
                    if active {
                        crate::chrome::colors().selected
                    } else {
                        crate::chrome::colors().hover
                    },
                );
            }
            let fg = if active || resp.hovered() {
                crate::chrome::colors().text
            } else {
                crate::chrome::colors().muted
            };
            ui.painter().text(
                rect.left_center() + egui::vec2(8. + indent, 0.),
                egui::Align2::LEFT_CENTER,
                label,
                if active {
                    super::chrome::bold(ui, 13.5)
                } else {
                    egui::FontId::proportional(13.5)
                },
                fg,
            );
            if let Some(n) = count {
                ui.painter().text(
                    rect.right_center() - egui::vec2(8., 0.),
                    egui::Align2::RIGHT_CENTER,
                    n.to_string(),
                    egui::FontId::monospace(11.5),
                    crate::chrome::colors().muted,
                );
            }
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                *current = value;
            }
            resp
        };
        ui.horizontal_top(|ui| {
            panel.show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width((width * 0.22 - 20.).clamp(140., 176.));
                    ui.set_min_height(height);
                    ui.label(RichText::new("Папки").font(super::chrome::bold(ui, 14.5)));
                    ui.add_space(6.);
                    ui.spacing_mut().item_spacing.y = 3.;
                    let counts = folder_counts(&self.entries);
                    let proxy = FOLDERS.len() - 1;
                    folder_row(
                        ui,
                        &mut filter,
                        Filter::Folder(proxy),
                        "Прокси",
                        self.loaded.then_some(counts[proxy]),
                        0.,
                    );
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.;
                        let (rect, toggle) =
                            ui.allocate_exact_size(egui::vec2(16., 30.), egui::Sense::click());
                        let center = rect.center();
                        let points = if self.accounts_collapsed {
                            [(-2.5, -4.), (2., 0.), (-2.5, 4.)]
                        } else {
                            [(-4., -2.5), (0., 2.), (4., -2.5)]
                        };
                        let stroke = egui::Stroke::new(1.3_f32, crate::chrome::colors().muted);
                        ui.painter().add(egui::Shape::line(
                            points.map(|(x, y)| center + egui::vec2(x, y)).to_vec(),
                            stroke,
                        ));
                        let toggle = toggle
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(if self.accounts_collapsed {
                                "Развернуть папки"
                            } else {
                                "Свернуть папки"
                            });
                        let accounts = folder_row(
                            ui,
                            &mut filter,
                            Filter::Accounts,
                            "Аккаунты",
                            self.loaded.then_some(self.entries.len() - counts[proxy]),
                            0.,
                        );
                        if toggle.clicked() || accounts.double_clicked() {
                            self.accounts_collapsed = !self.accounts_collapsed;
                        }
                    });
                    if self.accounts_collapsed {
                        return;
                    }
                    for (i, (_, label)) in FOLDERS.iter().take(proxy).enumerate() {
                        folder_row(
                            ui,
                            &mut filter,
                            Filter::Folder(i),
                            label,
                            self.loaded.then_some(counts[i]),
                            16.,
                        );
                    }
                })
            });
            panel.show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width((width * 0.295 - 20.).clamp(164., 210.));
                    ui.set_min_height(height);
                    self.list(ui, &mut action, filter);
                })
            });
            panel.show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.set_width((ui.available_width() - 2.).max(250.));
                    ui.set_min_height(height);
                    if self.editing {
                        ui.heading("Редактирование");
                    } else if self.current.is_some() {
                        self.details(ui, &mut action, height);
                    } else {
                        ui.add_space((height * 0.38 - 32.).max(24.));
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("Выберите запись")
                                    .font(super::chrome::bold(ui, 16.5)),
                            );
                            ui.add_space(4.);
                            ui.weak("Здесь появятся данные выбранной записи.");
                        });
                    }
                })
            });
        });
        let Some(store) = store else {
            ui.weak("Режим просмотра · данные хранилища не загружаются.");
            return;
        };
        self.status(ui);
        if self.editing {
            let modal = crate::chrome::modal("vault-editor").show(ui.ctx(), |ui| {
                ui.set_width((ui.ctx().screen_rect().width() - 64.).clamp(420., 540.));
                if matches!(store, Store::Demo(_)) {
                    ui.colored_label(
                        crate::chrome::colors().warning,
                        "Демо · не вводите настоящие пароли и адреса прокси.",
                    );
                    ui.add_space(4.);
                }
                egui::ScrollArea::vertical()
                    .id_salt(("vault-fields", self.generation))
                    .max_height((ui.ctx().screen_rect().height() - 150.).max(100.))
                    .show(ui, |ui| self.form(ui, &mut action));
                if self.message.as_ref().is_some_and(|(error, _)| *error) {
                    self.status(ui);
                }
                self.form_buttons(ui, &mut action);
            });
            if modal.backdrop_response.clicked() && action.is_none() {
                action = Some(self.cancel_action());
            }
        }
        if let Some(action) = action {
            self.apply(action, store, ui.ctx());
        }
    }
    fn details(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>, height: f32) {
        ui.heading(self.title.as_str());
        ui.weak(FOLDERS[self.folder].1);
        let proxy = FOLDERS[self.folder].0 == "proxy";
        let revealed = if proxy {
            &mut self.reveal_proxy
        } else {
            &mut self.reveal_password
        };
        let fields = if proxy {
            vec![("Ссылка или host:port", self.proxy_url.as_str(), true)]
        } else {
            vec![
                ("Логин или email", self.login.as_str(), false),
                ("Пароль", self.password.as_str(), true),
                (
                    "Почта для восстановления",
                    self.recovery_email.as_str(),
                    false,
                ),
                ("Ссылка на профиль", self.profile_url.as_str(), false),
            ]
        };
        egui::Frame::new()
            .fill(crate::chrome::colors().inset)
            .inner_margin(8)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt(("vault-details", self.generation))
                    .auto_shrink([false, false])
                    .max_height((height - 145.).max(130.))
                    .show(ui, |ui| {
                        for (label, value, secret) in
                            fields
                                .into_iter()
                                .chain([("Заметки", self.notes.as_str(), false)])
                        {
                            if !value.is_empty() {
                                ui.weak(label);
                                ui.add(
                                    egui::Label::new(if secret && !*revealed {
                                        "••••••••"
                                    } else {
                                        value
                                    })
                                    .selectable(true)
                                    .wrap(),
                                );
                                ui.add_space(5.);
                            }
                        }
                    });
            });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(if *revealed {
                    "Скрыть"
                } else {
                    "Показать"
                })
                .clicked()
            {
                *revealed = !*revealed;
            }
            if ui.add(super::chrome::primary("Изменить")).clicked() {
                self.editing = true;
                self.focus_title = true;
                *revealed = false;
                self.confirm_delete = false;
            }
            if let Some(current) = &self.current {
                if ui
                    .add_enabled(
                        FOLDERS[self.folder].0 != "proxy",
                        egui::Button::new("Копировать ID"),
                    )
                    .clicked()
                {
                    *action = Some(Action::CopyId(current.id.clone()));
                }
            }
        });
        ui.add_space(6.);
        ui.separator();
        self.delete_controls(ui, action);
    }

    fn list(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>, filter: Filter) {
        ui.label(
            RichText::new(match filter {
                Filter::Folder(i) => FOLDERS[i].1,
                Filter::Accounts => "Аккаунты",
                Filter::All => "Записи",
            })
            .font(super::chrome::bold(ui, 16.)),
        );
        if filter == Filter::Accounts {
            if !self.dirty && (self.current.is_some() || self.editing) {
                self.clear_form();
            }
            self.filter = filter;
            self.reveal_password = false;
            self.reveal_proxy = false;
            self.confirm_delete = false;
            ui.weak("Выберите папку аккаунтов.");
            return;
        }
        let mut changed = false;
        ui.horizontal(|ui| {
            changed = ui
                .add(
                    egui::TextEdit::singleline(&mut *self.query)
                        .hint_text("Поиск по названию")
                        .margin(egui::Margin::symmetric(6, 6))
                        .char_limit(100)
                        .desired_width((ui.available_width() - 26.).max(80.)),
                )
                .changed();
            if !self.query.is_empty() && ui.small_button("×").clicked() {
                self.query.zeroize();
                changed = true;
            }
        });
        changed |= filter != self.filter;
        if changed {
            if filter != self.filter && !self.dirty {
                self.clear_form();
            }
            self.filter = filter;
            self.reveal_password = false;
            self.reveal_proxy = false;
            self.confirm_delete = false;
            if self.current.is_none() && !self.dirty {
                self.folder = filter.default_folder();
            }
        }
        if !self.loaded {
            if self.message.is_some() {
                ui.weak("Список недоступен.");
            }
            return;
        }
        let query = Zeroizing::new(self.query.trim().to_lowercase());
        if changed
            && !self.dirty
            && self.current.as_ref().is_some_and(|c| {
                !self
                    .entries
                    .iter()
                    .any(|e| e.id == c.id && filter.matches(e, &query))
            })
        {
            self.clear_form();
        }
        let visible: Vec<_> = self
            .entries
            .iter()
            .filter(|e| filter.matches(e, &query))
            .collect();
        if visible.is_empty() {
            ui.weak(if query.is_empty() {
                "В этой папке пока нет записей."
            } else {
                "Ничего не найдено."
            });
        } else {
            ui.weak(format!(
                "Показано {} из {}",
                visible.len(),
                self.entries
                    .iter()
                    .filter(|e| filter.matches(e, ""))
                    .count()
            ));
        }
        let current = self.current.as_ref().map(|c| c.id.as_str());
        if current.is_some() && !visible.iter().any(|e| Some(e.id.as_str()) == current) {
            ui.weak("Открытая запись не входит в текущую выборку.");
        }
        let mut list = egui::ScrollArea::vertical()
            .id_salt("vault-entries")
            .max_height(MAX_LIST_HEIGHT);
        if changed {
            list = list.vertical_scroll_offset(0.);
        }
        let height = ui
            .spacing()
            .interact_size
            .y
            .max(ui.text_style_height(&egui::TextStyle::Body));
        let pitch = height + ui.spacing().item_spacing.y;
        let viewport = ui
            .available_height()
            .clamp(height, MAX_LIST_HEIGHT.max(height));
        let page = (viewport / pitch) as usize;
        if std::mem::take(&mut self.scroll_to_current) {
            if let Some(index) = visible.iter().position(|e| Some(e.id.as_str()) == current) {
                let id = ui.make_persistent_id(egui::Id::new("vault-entries"));
                let offset = egui::scroll_area::State::load(ui.ctx(), id)
                    .unwrap_or_default()
                    .offset
                    .y;
                let top = index as f32 * pitch;
                list = list
                    .vertical_scroll_offset(offset.clamp((top + height - viewport).max(0.), top));
            }
        }
        let focus_row = std::mem::take(&mut self.focus_row);
        list.show_rows(ui, height, visible.len(), |ui, range| {
            for index in range {
                let entry = visible[index];
                ui.push_id(&entry.id, |ui| {
                    ui.horizontal(|ui| {
                        let title = egui::Button::selectable(
                            current == Some(entry.id.as_str()),
                            entry.title.as_str(),
                        )
                        .truncate();
                        let response = ui.add(title).on_hover_text(&entry.title);
                        if focus_row && current == Some(entry.id.as_str()) {
                            response.request_focus();
                        }
                        if response.has_focus()
                            && !self.editing
                            && !egui::Popup::is_any_open(ui.ctx())
                        {
                            ui.memory_mut(|m| {
                                m.set_focus_lock_filter(
                                    response.id,
                                    egui::EventFilter {
                                        vertical_arrows: true,
                                        ..Default::default()
                                    },
                                )
                            });
                            let next = ui.input_mut(|input| {
                                use egui::Key::*;
                                [ArrowDown, ArrowUp, Home, End, PageDown, PageUp]
                                    .into_iter()
                                    .find(|&key| input.consume_key(egui::Modifiers::NONE, key))
                                    .map(|key| row_destination(index, visible.len(), page, key))
                            });
                            if let Some(next) = next {
                                if next != index {
                                    *action = Some(Action::Navigate(visible[next].id.clone()));
                                }
                                return;
                            }
                        }
                        if response.double_clicked()
                            || (response.has_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        {
                            *action = Some(Action::Edit(entry.id.clone()));
                        } else if response.clicked() {
                            response.request_focus();
                            if current != Some(entry.id.as_str()) {
                                *action = Some(Action::Select(entry.id.clone()));
                            }
                        }
                    });
                });
            }
        });
    }

    fn form(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let caption = if self.current.is_some() {
            "Изменить запись"
        } else {
            "Новая запись"
        };
        ui.label(
            RichText::new(format!("{} · {caption}", FOLDERS[self.folder].1))
                .font(super::chrome::bold(ui, 17.)),
        );
        ui.add_space(4.);
        ui.separator();
        ui.add_space(6.);
        let field_width = (ui.available_width() - 175.).clamp(120., 350.);
        let secret_width = (field_width - 84.).max(90.);
        egui::Grid::new(("vault-form", self.generation))
            .num_columns(2)
            .spacing([10.0, 8.0])
            .show(ui, |ui| {
                ui.label("Папка");
                if self.current.is_some() {
                    ui.label(FOLDERS[self.folder].1);
                } else {
                    egui::ComboBox::from_id_salt("vault-folder")
                        .width(field_width)
                        .selected_text(FOLDERS[self.folder].1)
                        .show_ui(ui, |ui| {
                            for (i, (_, label)) in FOLDERS.iter().enumerate() {
                                if ui.selectable_label(i == self.folder, *label).clicked()
                                    && i != self.folder
                                {
                                    *action = Some(Action::Folder(i));
                                }
                            }
                        });
                }
                ui.end_row();
                ui.label("Название");
                let title = ui.add(
                    egui::TextEdit::singleline(&mut *self.title)
                        .margin(egui::Margin::symmetric(8, 5))
                        .hint_text("Название записи")
                        .desired_width(field_width),
                );
                if std::mem::take(&mut self.focus_title) {
                    title.request_focus();
                }
                self.dirty |= title.changed();
                ui.end_row();

                if FOLDERS[self.folder].0 == "proxy" {
                    ui.label("Ссылка или host:port");
                    ui.horizontal(|ui| {
                        self.dirty |= private_field(
                            ui,
                            self.generation,
                            &mut self.proxy_url,
                            self.reveal_proxy,
                            secret_width,
                        );
                        if ui
                            .add(
                                egui::Button::new(if self.reveal_proxy {
                                    "Скрыть"
                                } else {
                                    "Показать"
                                })
                                .min_size(egui::vec2(76., 26.)),
                            )
                            .clicked()
                        {
                            self.reveal_proxy = !self.reveal_proxy;
                        }
                    });
                    ui.end_row();
                } else {
                    ui.label("Логин или email");
                    self.dirty |= ui
                        .add(
                            egui::TextEdit::singleline(&mut *self.login)
                                .margin(egui::Margin::symmetric(8, 5))
                                .desired_width(field_width),
                        )
                        .changed();
                    ui.end_row();
                    ui.label("Пароль");
                    ui.horizontal(|ui| {
                        self.dirty |= private_field(
                            ui,
                            self.generation,
                            &mut self.password,
                            self.reveal_password,
                            secret_width,
                        );
                        if ui
                            .add(
                                egui::Button::new(if self.reveal_password {
                                    "Скрыть"
                                } else {
                                    "Показать"
                                })
                                .min_size(egui::vec2(76., 26.)),
                            )
                            .clicked()
                        {
                            self.reveal_password = !self.reveal_password;
                        }
                    });
                    ui.end_row();
                    ui.label("Почта для восстановления");
                    self.dirty |= ui
                        .add(
                            egui::TextEdit::singleline(&mut *self.recovery_email)
                                .margin(egui::Margin::symmetric(8, 5))
                                .desired_width(field_width),
                        )
                        .changed();
                    ui.end_row();
                    ui.label("Ссылка на профиль");
                    self.dirty |= ui
                        .add(
                            egui::TextEdit::singleline(&mut *self.profile_url)
                                .margin(egui::Margin::symmetric(8, 5))
                                .desired_width(field_width),
                        )
                        .changed();
                    ui.end_row();
                }
                ui.label("Заметки");
                self.dirty |= ui
                    .add(
                        egui::TextEdit::multiline(&mut *self.notes)
                            .margin(egui::Margin::symmetric(8, 5))
                            .desired_rows(4)
                            .desired_width(field_width),
                    )
                    .changed();
                ui.end_row();
            });
        if let Some(current) = &self.current {
            ui.weak(format!("ID: {}", current.id));
        }
    }

    fn cancel_action(&self) -> Action {
        self.current
            .as_ref()
            .map(|c| &c.id)
            .or(self.previous_selection.as_ref())
            .map_or(Action::Clear, |id| Action::Select(id.clone()))
    }

    fn form_buttons(&self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        super::chrome::toolbar(ui, |ui| {
            if self.dirty {
                ui.weak("Есть несохранённые изменения.");
            }
            super::chrome::trailing(ui, |ui| {
                if ui.add(crate::chrome::primary("Сохранить")).clicked() {
                    *action = Some(Action::Save);
                }
                if ui.button("Отмена").clicked() {
                    *action = Some(self.cancel_action());
                }
            });
        });
    }
    fn delete_controls(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        if self.current.is_some() {
            if self.confirm_delete {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(
                        crate::chrome::colors().error,
                        "Удалить запись без возможности восстановления?",
                    );
                    if ui
                        .add(super::chrome::destructive("Удалить навсегда"))
                        .clicked()
                    {
                        *action = Some(Action::Delete);
                    }
                    if ui.button("Отмена").clicked() {
                        *action = Some(Action::CancelDelete);
                    }
                });
            } else if ui
                .add(super::chrome::destructive("Удалить").frame(false))
                .clicked()
            {
                self.confirm_delete = true;
            }
        }
    }

    fn apply(&mut self, action: Action, store: Store<'_>, ctx: &egui::Context) {
        if let Action::Folder(index) = &action {
            if self.current.is_some() {
                return;
            }
            if (FOLDERS[*index].0 == "proxy") == (FOLDERS[self.folder].0 == "proxy") {
                self.folder = *index;
                return;
            }
        }
        if let Action::Edit(id) = &action {
            if self.current.as_ref().is_some_and(|c| c.id == *id) {
                self.editing = true;
                self.focus_title = true;
                self.reveal_password = false;
                self.reveal_proxy = false;
                self.confirm_delete = false;
                return;
            }
        }
        if self.dirty
            && matches!(
                action,
                Action::New
                    | Action::Select(_)
                    | Action::Navigate(_)
                    | Action::Edit(_)
                    | Action::Clear
                    | Action::Folder(_)
                    | Action::Reload
            )
        {
            self.pending = Some(action);
            self.reveal_password = false;
            self.reveal_proxy = false;
            self.confirm_delete = false;
            return;
        }
        match action {
            Action::Folder(i) => {
                self.clear_form();
                self.editing = true;
                self.focus_title = true;
                self.folder = i;
            }
            Action::Reload => match self.reload(store) {
                Ok(()) => self.message = Some((false, "Список обновлён.".into())),
                Err(error) => self.message = Some((true, error)),
            },
            Action::Edit(id) => match self.load(store, &id) {
                Ok(()) => {
                    self.message = None;
                    self.editing = true;
                    self.focus_title = true;
                }
                Err(error) => self.message = Some((true, error)),
            },
            Action::Navigate(id) => match self.load(store, &id) {
                Ok(()) => {
                    self.message = None;
                    self.focus_row = true;
                    self.scroll_to_current = true;
                }
                Err(error) => {
                    self.mask();
                    self.message = Some((true, error));
                }
            },
            Action::Select(id) => match self.load(store, &id) {
                Ok(()) => self.message = None,
                Err(error) => self.message = Some((true, error)),
            },
            Action::New => {
                let previous = self.current.as_ref().map(|c| c.id.clone());
                self.clear_form();
                self.previous_selection = previous;
                self.editing = true;
                self.focus_title = true;
                self.message = None;
            }
            Action::Save => self.save(store),
            Action::Delete => self.delete(store),
            Action::CancelDelete => self.confirm_delete = false,
            Action::Clear => {
                self.clear_form();
                self.message = None;
            }
            Action::CopyId(id) => {
                ctx.copy_text(id);
                self.message = Some((false, "ID скопирован.".into()));
            }
        }
    }

    fn reload(&mut self, store: Store<'_>) -> Result<(), String> {
        self.clear_form();
        self.loaded = false;
        self.entries.clear();
        self.confirm_delete = false;
        self.reveal_password = false;
        self.reveal_proxy = false;
        let value = match store {
            Store::Disk(p) => vault::list(p),
            Store::Demo(d) => d.borrow().list(),
        }?;
        self.set_entries(&value)
    }

    fn set_entries(&mut self, value: &Value) -> Result<(), String> {
        let rows = value
            .get("entries")
            .and_then(Value::as_array)
            .ok_or_else(|| "Ответ хранилища без списка записей.".to_string())?;
        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let id = row.get("id").and_then(Value::as_str).unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            let title = row
                .get("title")
                .and_then(Value::as_str)
                .ok_or("Не указано название записи.")?;
            entries.push(Entry {
                id: id.to_owned(),
                title: title.to_owned(),
                search_title: Zeroizing::new(title.to_lowercase()),
                folder: FOLDERS
                    .iter()
                    .position(|(_, label)| row["folder"] == *label)
                    .ok_or("Неизвестная папка записи.")?,
            });
        }
        self.entries = entries;
        self.loaded = true;
        Ok(())
    }

    fn load(&mut self, store: Store<'_>, id: &str) -> Result<(), String> {
        let mut row = match store {
            Store::Disk(p) => vault::get(p, id),
            Store::Demo(d) => d.borrow().get(id),
        }?;
        let result = self.fill(&row, id);
        clear_strings(&mut row);
        result
    }

    fn fill(&mut self, row: &Value, id: &str) -> Result<(), String> {
        let revision = row
            .get("revision")
            .and_then(Value::as_u64)
            .ok_or_else(|| "В записи нет корректной версии.".to_string())?;
        let folder_key = row
            .get("folder")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let folder = FOLDERS
            .iter()
            .position(|(key, _)| *key == folder_key)
            .ok_or_else(|| "Неизвестная папка записи.".to_string())?;
        let entry_id = row
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(id)
            .to_owned();

        self.clear_form();
        self.folder = folder;
        self.title = text(row, "title");
        if FOLDERS[folder].0 == "proxy" {
            self.proxy_url = text(row, "proxy_url");
        } else {
            self.login = text(row, "login");
            self.password = text(row, "password");
            self.recovery_email = text(row, "recovery_email");
            self.profile_url = text(row, "profile_url");
        }
        self.notes = text(row, "notes");
        self.current = Some(Current {
            id: entry_id,
            revision,
        });
        Ok(())
    }

    fn payload(&self) -> Value {
        let folder = FOLDERS[self.folder].0;
        let mut row = json!({
            "folder": folder,
            "title": self.title.trim(),
            "notes": self.notes.as_str(),
        });
        if folder == "proxy" {
            row["proxy_url"] = json!(self.proxy_url.trim());
        } else {
            row["login"] = json!(self.login.trim());
            row["password"] = json!(self.password.as_str());
            row["recovery_email"] = json!(self.recovery_email.trim());
            row["profile_url"] = json!(self.profile_url.trim());
        }
        if let Some(current) = &self.current {
            row["id"] = Value::String(current.id.clone());
            row["revision"] = Value::from(current.revision);
        }

        row
    }

    fn save(&mut self, store: Store<'_>) {
        if self.title.trim().is_empty() {
            self.message = Some((true, "Введите название записи.".into()));
            return;
        }
        let folder = FOLDERS[self.folder].0;
        if folder == "proxy" {
            if self.proxy_url.trim().is_empty() {
                self.message = Some((true, "Введите ссылку на прокси или адрес host:port.".into()));
                return;
            }
        } else if self.login.trim().is_empty() {
            self.message = Some((true, "Введите логин или email аккаунта.".into()));
            return;
        }

        let mut row = self.payload();
        let result = match store {
            Store::Disk(p) => vault::save_and_select(p, &row),
            Store::Demo(d) => d.borrow_mut().save(&row),
        };
        clear_strings(&mut row);
        match result {
            Ok(id) => {
                self.filter = Filter::Folder(self.folder);
                let query = Zeroizing::new(self.query.trim().to_lowercase());
                let result = self.reload(store).and_then(|_| {
                    let entry = self
                        .entries
                        .iter()
                        .find(|e| e.id == id)
                        .ok_or_else(|| "Запись больше не найдена.".to_owned())?;
                    if !self.filter.matches(entry, &query) {
                        return Ok(false);
                    }
                    self.load(store, &id)?;
                    Ok(true)
                });
                match result {
                    Ok(visible) => {
                        self.scroll_to_current = visible;
                        self.message = Some((
                            false,
                            if visible {
                                "Запись сохранена."
                            } else {
                                "Запись сохранена. Очистите поиск, чтобы увидеть её."
                            }
                            .into(),
                        ));
                    }
                    Err(error) => {
                        self.message = Some((
                            true,
                            format!("Запись сохранена, но список не обновлён: {error}"),
                        ));
                    }
                }
            }
            Err(error) => self.message = Some((true, error)),
        }
    }

    fn delete(&mut self, store: Store<'_>) {
        let Some(current) = &self.current else {
            self.message = Some((true, "Сначала выберите запись.".into()));
            return;
        };
        let id = current.id.clone();
        let revision = current.revision;
        let result = match store {
            Store::Disk(p) => vault::delete(p, &id, revision),
            Store::Demo(d) => d.borrow_mut().delete(&id, revision),
        };
        match result {
            Ok(()) => {
                self.clear_form();
                match self.reload(store) {
                    Ok(()) => self.message = Some((false, "Запись удалена.".into())),
                    Err(error) => {
                        self.message = Some((
                            true,
                            format!("Запись удалена, но список не обновлён: {error}"),
                        ));
                    }
                }
            }
            Err(error) => self.message = Some((true, error)),
        }
    }

    fn clear_form(&mut self) {
        self.current = None;
        self.previous_selection = None;
        self.focus_row = false;
        self.leave = None;
        self.editing = false;
        self.focus_title = false;
        self.scroll_to_current = false;
        self.folder = self.filter.default_folder();
        self.pending = None;
        self.dirty = false;
        self.generation = self.generation.wrapping_add(1);
        self.title.zeroize();
        self.login.zeroize();
        self.password.zeroize();
        self.recovery_email.zeroize();
        self.profile_url.zeroize();
        self.proxy_url.zeroize();
        self.notes.zeroize();
        self.reveal_password = false;
        self.reveal_proxy = false;
        self.confirm_delete = false;
    }

    fn status(&self, ui: &mut egui::Ui) {
        if let Some((error, text)) = &self.message {
            ui.label(RichText::new(text.as_str()).small().color(if *error {
                crate::chrome::colors().error
            } else {
                crate::chrome::colors().good
            }));
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.clear_form();
        self.entries.clear();
        self.message = None;
    }
}

fn text(row: &Value, key: &str) -> Zeroizing<String> {
    Zeroizing::new(
        row.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    )
}

fn clear_strings(row: &mut Value) {
    if let Some(fields) = row.as_object_mut() {
        for value in fields.values_mut() {
            if let Value::String(s) = value {
                s.zeroize();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn idx(key: &str) -> usize {
        FOLDERS.iter().position(|(k, _)| *k == key).unwrap()
    }
    #[test]
    fn folders_count_independently_and_search_titles_only() {
        let mut e = Editor::default();
        e.set_entries(&json!({"entries":[
            {"id":"hidden","title":"ДОМ","folder":"Прокси"},
            {"id":"2","title":"Дом","folder":"Google"},
            {"id":"3","title":"Channel","folder":"YouTube"}
        ]}))
        .unwrap();
        let counts = folder_counts(&e.entries);
        assert_eq!(counts[idx("proxy")], 1);
        assert_eq!(counts[idx("google")], 1);
        assert_eq!(counts[idx("instagram")], 0);
        let count = |f: Filter, q: &str| e.entries.iter().filter(|row| f.matches(row, q)).count();
        assert_eq!(count(Filter::All, "дом"), 2);
        assert_eq!(count(Filter::Accounts, "дом"), 1);
        assert_eq!(count(Filter::Accounts, ""), 2);
        assert_eq!(count(Filter::Folder(idx("proxy")), "дом"), 1);
        assert_eq!(count(Filter::All, "hidden"), 0);
        assert_eq!(count(Filter::All, "youtube"), 0);
        assert_eq!(count(Filter::All, "chan"), 1);
        e.set_entries(&json!({"entries":[]})).unwrap();
        assert!(e.loaded && e.entries.is_empty());
    }
    #[test]
    fn changing_record_masks_secrets_and_uses_only_visible_fields() {
        let mut e = Editor::default();
        e.fill(&json!({"folder":"google","revision":4,"title":"Test","login":"name","password":"private","proxy_url":"unused"}),"A").unwrap();
        let payload = e.payload();
        assert_eq!(payload["id"], "A");
        assert_eq!(payload["revision"], 4);
        assert!(payload.get("proxy_url").is_none() && e.proxy_url.is_empty());
        e.reveal_password = true;
        e.confirm_delete = true;
        e.fill(&json!({"folder":"proxy","revision":1,"title":"Proxy","proxy_url":"host:80","login":"unused"}),"B").unwrap();
        assert!(!e.reveal_password && !e.reveal_proxy && !e.confirm_delete);
        assert!(e.password.is_empty() && e.login.is_empty());
        let payload = e.payload();
        assert_eq!(payload["proxy_url"], "host:80");
        assert!(payload.get("login").is_none() && payload.get("password").is_none());
        e.apply(
            Action::Folder(idx("google")),
            Store::Disk(Path::new("unused")),
            &egui::Context::default(),
        );
        assert_eq!(e.folder, idx("proxy"));
    }
    #[test]
    fn edit_selected_record_masks_private_fields_and_keeps_changes() {
        let mut e = Editor::default();
        e.fill(&json!({"folder":"google","revision":4,"title":"Test","login":"name","password":"private"}),"A").unwrap();
        e.reveal_password = true;
        e.confirm_delete = true;
        e.dirty = true;
        e.apply(
            Action::Edit("A".into()),
            Store::Disk(Path::new("unused")),
            &egui::Context::default(),
        );
        assert!(
            e.editing && e.dirty && !e.reveal_password && !e.confirm_delete && e.pending.is_none()
        );
        assert_eq!(e.password.as_str(), "private");
    }
    #[test]
    fn accounts_heading_clears_display_but_keeps_dirty_draft() {
        for dirty in [true, false] {
            let mut e = Editor::default();
            e.fill(&json!({"folder":"google","revision":4,"title":"Test","login":"name","password":"private"}),"A").unwrap();
            e.reveal_password = true;
            e.dirty = dirty;
            let _ = egui::Context::default().run(Default::default(), |ctx| {
                egui::CentralPanel::default()
                    .show(ctx, |ui| e.list(ui, &mut None, Filter::Accounts));
            });
            assert!(!e.reveal_password);
            assert_eq!(e.current.is_some(), dirty);
            assert_eq!(e.password.is_empty(), !dirty);
        }
    }
    #[test]
    fn tab_change_and_quit_protect_the_draft() {
        let mut editor = Editor::default();
        let mut page = 1;
        editor.request_leave(&mut page, false);
        assert_eq!(page, 1);
        editor.dirty = true;
        editor.password.push_str("draft");
        editor.reveal_password = true;
        editor.confirm_delete = true;
        editor.request_leave(&mut page, false);
        assert_eq!(page, 3);
        assert!(!editor.reveal_password && !editor.confirm_delete);
        assert!(!editor.finish_leave(&mut page, false));
        assert_eq!(editor.password.as_str(), "draft");
        assert!(editor.dirty);
        editor.request_leave(&mut page, true);
        assert!(!editor.finish_leave(&mut page, false));
        assert!(editor.dirty);
        page = 2;
        editor.request_leave(&mut page, false);
        assert!(!editor.finish_leave(&mut page, true));
        assert_eq!(page, 2);
        assert!(editor.password.is_empty() && !editor.dirty);
        page = 3;
        editor.dirty = true;
        editor.request_leave(&mut page, true);
        assert!(editor.finish_leave(&mut page, true));
        assert!(!editor.dirty);
    }

    #[test]
    fn draft_is_kept_until_explicit_discard() {
        let ctx = egui::Context::default();
        let store = Store::Disk(Path::new("unused"));
        let mut e = Editor::default();
        e.filter = Filter::Folder(idx("youtube"));
        e.apply(Action::New, store, &ctx);
        assert_eq!(e.folder, idx("youtube"));
        e.password.push_str("draft");
        e.dirty = true;
        e.reveal_password = true;
        for action in [
            Action::New,
            Action::Reload,
            Action::Clear,
            Action::Select("other".into()),
            Action::Edit("other".into()),
            Action::Folder(idx("proxy")),
        ] {
            e.apply(action, store, &ctx);
            assert!(e.pending.take().is_some() && e.dirty && !e.reveal_password);
            assert_eq!(e.password.as_str(), "draft");
        }
        e.clear_form();
        assert!(e.password.is_empty() && !e.dirty);
        e.apply(Action::Folder(idx("proxy")), store, &ctx);
        assert_eq!(e.folder, idx("proxy"));
    }
    #[test]
    fn masked_cut_preserves_selection_and_does_not_copy() {
        let ctx = egui::Context::default();
        let mut value = "demo-private".to_string();
        for step in 0..3 {
            let mut input = egui::RawInput::default();
            if step == 1 {
                input.events.push(egui::Event::Key {
                    key: egui::Key::A,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::COMMAND,
                });
            }
            if step == 2 {
                input.events.extend([egui::Event::Copy, egui::Event::Cut]);
            }
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let id = ui.make_persistent_id(("vault-private", 1u64));
                    ui.memory_mut(|m| m.request_focus(id));
                    private_field(ui, 1, &mut value, false, 240.);
                });
            });
            assert!(output.platform_output.commands.is_empty());
            assert_eq!(value, "demo-private");
        }
    }
    #[test]
    fn new_dialog_focuses_title_and_escape_protects_draft() {
        let ctx = egui::Context::default();
        let mut editor = Editor::default();
        editor.set_entries(&json!({"entries":[]})).unwrap();
        editor.filter = Filter::Folder(idx("google"));
        let store = Store::Disk(Path::new("unused"));
        editor.apply(Action::New, store, &ctx);
        let frame = |editor: &mut Editor, events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(940., 540.),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| editor.show(ui, store));
            });
        };
        frame(&mut editor, vec![]);
        frame(&mut editor, vec![egui::Event::Text("Тест".into())]);
        assert_eq!(editor.title.as_str(), "Тест");
        assert!(editor.dirty);
        frame(
            &mut editor,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
        );
        assert!(matches!(editor.pending, Some(Action::Clear)));
        assert_eq!(editor.title.as_str(), "Тест");
    }

    #[test]
    fn editor_renders_metadata_and_both_forms_without_storage() {
        let ctx = egui::Context::default();
        let mut editor = Editor::default();
        editor
            .set_entries(&json!({"entries":[{"id":"a","folder":"Прокси","title":"Test"}]}))
            .unwrap();
        for folder in [idx("proxy"), idx("google")] {
            editor.editing = true;
            editor.folder = folder;
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default()
                    .show(ctx, |ui| editor.show(ui, Store::Disk(Path::new("unused"))));
            });
            assert!(!editor.dirty && editor.current.is_none());
        }
    }
}

#[test]
fn preview_browses_folders_without_opening_a_store() {
    let mut editor = Editor::default();
    let ctx = egui::Context::default();
    for _ in 0..2 {
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| editor.preview(ui));
        });
        assert!(!editor.loaded && editor.entries.is_empty() && editor.current.is_none());
        assert!(!editor.editing && editor.message.is_none());
    }
    assert!(matches!(editor.filter,Filter::Folder(i) if FOLDERS[i].0=="proxy"));
}

#[test]
fn demo_edits_survive_navigation_but_not_another_session() {
    let demo = RefCell::new(DemoVault::default());
    let store = Store::Demo(&demo);
    let ctx = egui::Context::default();
    let mut editor = Editor::default();
    editor.reload(store).unwrap();
    for (folder, (key, _)) in FOLDERS.iter().enumerate() {
        editor.filter = Filter::Folder(folder);
        editor.apply(Action::New, store, &ctx);
        editor.title.push_str(key);
        if *key == "proxy" {
            editor.proxy_url.push_str("demo.invalid:8080");
        } else {
            editor.login.push_str("test@example.invalid");
            editor.password.push_str("test-value");
        }
        editor.apply(Action::Save, store, &ctx);
        assert!(!editor.editing && editor.current.is_some());
        assert!(!editor.reveal_password && !editor.reveal_proxy);
    }
    assert_eq!(folder_counts(&editor.entries), [1; 5]);
    let id = editor.current.as_ref().unwrap().id.clone();
    drop(editor);
    let mut next = Editor::default();
    next.reload(store).unwrap();
    next.apply(Action::Edit(id.clone()), store, &ctx);
    assert_eq!(next.proxy_url.as_str(), "demo.invalid:8080");
    next.title.push_str(" new");
    next.apply(Action::Save, store, &ctx);
    assert_eq!(next.current.as_ref().unwrap().revision, 2);
    assert_eq!(next.title.as_str(), "proxy new");
    next.apply(Action::Delete, store, &ctx);
    assert!(next.current.is_none() && next.proxy_url.is_empty());
    assert_eq!(next.entries.len(), 4);
    assert!(demo.borrow().get(&id).is_err());
    assert_eq!(DemoVault::default().list().unwrap(), json!({"entries":[]}));
}

#[test]
fn demo_vault_rolls_back_invalid_and_stale_changes() {
    let mut demo = DemoVault::default();
    let id = demo.save(&json!({"folder":"google","title":"A","login":"test@example.invalid","password":"test-value"})).unwrap();
    let mut row = demo.get(&id).unwrap();
    row["title"] = json!("B");
    demo.save(&row).unwrap();
    assert!(demo.save(&row).is_err());
    assert!(demo.delete(&id, 1).is_err());
    row["revision"] = json!(2);
    row["title"] = json!("");
    assert!(demo.save(&row).is_err());
    assert_eq!(demo.get(&id).unwrap()["revision"], 2);
    assert_eq!(
        demo.list().unwrap(),
        json!({"entries":[{"id":id,"folder":"Google","title":"B"}]})
    );
}

#[test]
fn filtered_save_and_cancel_restore_only_matching_details() {
    let demo = RefCell::new(DemoVault::default());
    let store = Store::Demo(&demo);
    let ctx = egui::Context::default();
    let mut e = Editor::default();
    e.reload(store).unwrap();
    e.filter = Filter::Folder(0);
    e.query.push_str("  еСт ");
    e.apply(Action::New, store, &ctx);
    e.title.push_str("Тест");
    e.login.push_str("test@example.invalid");
    e.apply(Action::Save, store, &ctx);
    let id = e.current.as_ref().unwrap().id.clone();
    assert_eq!(e.query.as_str(), "  еСт ");
    e.apply(Action::New, store, &ctx);
    assert!(e.current.is_none() && e.login.is_empty());
    e.dirty = true;
    e.apply(e.cancel_action(), store, &ctx);
    let action = e.pending.take().unwrap();
    e.clear_form();
    e.apply(action, store, &ctx);
    assert_eq!(e.current.as_ref().unwrap().id, id);
    assert!(!e.editing && !e.reveal_password);
    e.apply(Action::Edit(id.clone()), store, &ctx);
    e.title.clear();
    e.title.push_str("Другое");
    e.apply(Action::Save, store, &ctx);
    assert!(e.current.is_none() && e.login.is_empty() && !e.editing);
    assert_eq!(e.query.as_str(), "  еСт ");
    assert_eq!(demo.borrow().get(&id).unwrap()["title"], "Другое");
}

#[test]
fn keyboard_moves_through_search_results_and_enter_opens_selected_entry() {
    use egui::Key::*;
    assert_eq!(row_destination(0, 3, 10, ArrowUp), 0);
    assert_eq!(row_destination(2, 3, 10, ArrowDown), 2);
    assert_eq!(row_destination(0, 23, 10, PageDown), 10);
    assert_eq!(row_destination(3, 23, 10, PageUp), 0);
    let demo = RefCell::new(DemoVault::default());
    let store = Store::Demo(&demo);
    let ctx = egui::Context::default();
    let mut e = Editor::default();
    e.reload(store).unwrap();
    e.filter = Filter::Folder(0);
    for title in ["A test", "B hidden", "C test", "D test"] {
        e.apply(Action::New, store, &ctx);
        e.title.push_str(title);
        e.login.push_str("test@example.invalid");
        e.apply(Action::Save, store, &ctx);
    }
    e.query.push_str("test");
    e.focus_row = true;
    let frame = |e: &mut Editor, key: Option<egui::Key>| {
        let events = key
            .into_iter()
            .map(|key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            })
            .collect();
        let _ = ctx.run(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| e.show(ui, store));
            },
        );
    };
    frame(&mut e, None);
    frame(&mut e, None);
    for (key, title) in [
        (Home, "A test"),
        (ArrowDown, "C test"),
        (End, "D test"),
        (ArrowUp, "C test"),
        (Enter, "C test"),
    ] {
        e.reveal_password = true;
        frame(&mut e, Some(key));
        assert_eq!(e.title.as_str(), title, "{key:?}");
        assert!(!e.reveal_password);
        frame(&mut e, None);
        frame(&mut e, None);
    }
    assert!(e.editing);
}
