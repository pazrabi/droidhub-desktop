//! Редактор зашифрованного хранилища DroidHub для нативного интерфейса.
//!
//! Список записей читается при открытии раздела. Полная запись
//! открывается по выбору строки. Пароль и прокси показываются в
//! маскированном виде, а все поля очищаются через `zeroize` при
//! сохранении, удалении и закрытии раздела.

use super::chrome;
use droidhub_core::google_warmup_store::PlanStore;
use droidhub_core::vault::{self, DemoVault};
use eframe::egui::{self, RichText};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::path::Path;
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Copy)]
pub(super) enum Store<'a> {
    Disk(&'a Path),
    Demo(&'a RefCell<DemoVault>),
}

impl Store<'_> {
    // Проверяем только выбранный аккаунт. Демо не читает планы из профиля.
    fn has_plan(self, id: &str) -> Result<bool, String> {
        let Self::Disk(path) = self else {
            return Ok(false);
        };
        Ok(
            PlanStore::new(path.with_file_name("google_warmup_plans.json"))
                .unfinished()?
                .iter()
                .any(|plan| plan.account_entry_id == id),
        )
    }
}

/// Папки хранилища: ключ в файле и подпись в интерфейсе.
const FOLDERS: [(&str, &str); 5] = [
    ("youtube", "YouTube"),
    ("tiktok", "TikTok"),
    ("instagram", "Instagram"),
    ("google", "Google"),
    ("proxy", "Прокси"),
];

const PROXY: usize = FOLDERS.len() - 1;
const GOOGLE: usize = 3;
const ROW_HEIGHT: f32 = 48.;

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
    #[cfg(test)]
    All,
    #[default]
    Accounts,
    Folder(usize),
}
impl Filter {
    fn default_folder(self) -> usize {
        match self {
            Self::Folder(i) => i,
            _ => GOOGLE,
        }
    }
    fn matches(self, entry: &Entry, query: &str) -> bool {
        let included = match self {
            #[cfg(test)]
            Self::All => true,
            Self::Accounts => entry.folder != PROXY,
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
    plan: Result<bool, String>,
}

enum Action {
    Reload,
    Select(String),
    Navigate(String),
    Edit(String),
    New,
    Folder(usize),
    Save,
    RequestDelete,
    Delete,
    CancelDelete,
    Clear,
    CopyId,
    OpenPlan,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Leave {
    Page(usize),
    Quit,
}

#[derive(Default)]
pub struct Editor {
    initialized: bool,
    show_search: bool,
    open_plan: Option<String>,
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

    pub(super) fn take_open_plan(&mut self) -> Option<String> {
        self.open_plan.take()
    }

    fn discard_dialog(ctx: &egui::Context) -> Option<bool> {
        let modal = chrome::modal("vault-discard").show(ctx, |ui| {
            ui.set_width(410.);
            ui.label(RichText::new("Выйти без сохранения?").font(chrome::bold(ui, 17.)));
            ui.label("Изменения записи будут потеряны.");
            ui.add_space(8.);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(chrome::primary("Вернуться к редактированию"))
                    .clicked()
                {
                    return Some(false);
                }
                if ui.add(chrome::destructive("Не сохранять")).clicked() {
                    return Some(true);
                }
                None
            })
            .inner
        });
        modal
            .inner
            .or_else(|| modal.should_close().then_some(false))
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
        if self.leave.is_some() {
            if let Some(discard) = Self::discard_dialog(ctx) {
                if self.finish_leave(page, discard) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                ctx.request_repaint();
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, store: Store<'_>) {
        if !self.initialized {
            self.initialized = true;
            if !self.loaded {
                if let Err(e) = self.reload(store) {
                    self.message = Some((true, e));
                }
            }
        }
        if self.leave.is_some() || self.pending.is_some() {
            ui.add_enabled_ui(false, |ui| self.form(ui, &mut None, store));
            if self.pending.is_some() {
                if let Some(discard) = Self::discard_dialog(ui.ctx()) {
                    if let Some(action) = self.pending.take().filter(|_| discard) {
                        self.clear_form();
                        self.apply(action, store, ui.ctx());
                    }
                    ui.ctx().request_repaint();
                }
            }
            return;
        }
        let mut action = None;
        if self.editing {
            let escape = !egui::Popup::is_any_open(ui.ctx())
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            self.form(ui, &mut action, store);
            if escape {
                action = Some(self.cancel_action());
            }
        } else {
            self.browser(ui, &mut action, matches!(store, Store::Demo(_)));
            if self.confirm_delete {
                action = self.delete_dialog(ui.ctx());
            }
        }
        if let Some(action) = action {
            self.apply(action, store, ui.ctx());
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn preview(&mut self, ui: &mut egui::Ui) {
        ui.heading("Хранилище");
        self.filters(ui);
        ui.weak("В режиме просмотра записи скрыты.");
    }

    fn browser(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>, demo: bool) {
        chrome::toolbar(ui, |ui| {
            ui.label(RichText::new("Хранилище").font(chrome::bold(ui, 19.)));
            if self.loaded {
                chrome::trailing(ui, |ui| {
                    if ui.add(chrome::primary("Добавить")).clicked() {
                        *action = Some(Action::New);
                    }
                    ui.menu_button("…", |ui| {
                        if ui.button("Обновить список").clicked() {
                            *action = Some(Action::Reload);
                            ui.close();
                        }
                        if !self.show_search
                            && self.query.is_empty()
                            && self.filter_count() <= 4
                            && ui.button("Поиск по названию").clicked()
                        {
                            self.show_search = true;
                            ui.close();
                        }
                    })
                    .response
                    .on_hover_text("Действия со списком");
                });
            }
        });
        ui.add_space(6.);
        if !self.loaded {
            chrome::surface().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Не удалось загрузить список").font(chrome::bold(ui, 16.)));
                self.status(ui);
                ui.add_space(4.);
                if ui.add(chrome::primary("Повторить загрузку")).clicked() {
                    *action = Some(Action::Reload);
                }
            });
            return;
        }
        if demo {
            ui.weak("Демо · вымышленные записи хранятся до выхода.");
        }
        let changed = self.filters(ui);
        self.status(ui);
        ui.add_space(4.);
        self.list(ui, action, changed);
    }

    fn filter_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| self.filter.matches(entry, ""))
            .count()
    }

    fn change_filter(&mut self, filter: Filter) {
        self.mask();
        if self.dirty {
            return;
        }
        self.filter = filter;
        self.query.zeroize();
        self.show_search = false;
        self.clear_form();
        self.message = None;
    }

    fn filters(&mut self, ui: &mut egui::Ui) -> bool {
        let mut filter = self.filter;
        let mut proxies = filter == Filter::Folder(PROXY);
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            if chrome::segmented(
                ui,
                &mut proxies,
                &[(false, "Аккаунты", None), (true, "Прокси", None)],
            ) {
                filter = if proxies {
                    Filter::Folder(PROXY)
                } else {
                    Filter::Accounts
                };
            }
            if !proxies {
                egui::ComboBox::from_id_salt("vault-accounts-folder")
                    .selected_text(match filter {
                        Filter::Folder(i) => FOLDERS[i].1,
                        _ => "Все папки",
                    })
                    .width(140.)
                    .show_ui(ui, |ui| {
                        let counts = folder_counts(&self.entries);
                        ui.selectable_value(&mut filter, Filter::Accounts, "Все папки");
                        for (i, (_, label)) in FOLDERS.iter().take(PROXY).enumerate() {
                            let name = if counts[i] == 0 {
                                label.to_string()
                            } else {
                                format!("{label} · {}", counts[i])
                            };
                            ui.selectable_value(&mut filter, Filter::Folder(i), name);
                        }
                    });
            }
            if self.filter != filter {
                self.change_filter(filter);
                changed = true;
            }
            if self.loaded
                && (self.show_search || !self.query.is_empty() || self.filter_count() > 4)
            {
                let response = ui.add(
                    egui::TextEdit::singleline(&mut *self.query)
                        .hint_text("Поиск по названию")
                        .margin(egui::Margin::symmetric(8, 5))
                        .char_limit(100)
                        .desired_width(185.),
                );
                let mut searched = response.changed();
                if (self.show_search || !self.query.is_empty())
                    && ui
                        .small_button("×")
                        .on_hover_text("Очистить поиск")
                        .clicked()
                {
                    self.query.zeroize();
                    self.show_search = false;
                    searched = true;
                }
                if searched {
                    self.mask();
                    self.message = None;
                    let query = Zeroizing::new(self.query.trim().to_lowercase());
                    if self.current.as_ref().is_some_and(|c| {
                        !self
                            .entries
                            .iter()
                            .any(|e| e.id == c.id && self.filter.matches(e, &query))
                    }) {
                        self.clear_form();
                    }
                    changed = true;
                }
            }
        });
        changed
    }

    fn list(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>, changed: bool) {
        let query = Zeroizing::new(self.query.trim().to_lowercase());
        let visible: Vec<_> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| self.filter.matches(e, &query).then_some(i))
            .collect();
        if visible.is_empty() {
            chrome::surface().show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !query.is_empty() {
                    ui.label("Ничего не найдено");
                    if ui.button("Очистить поиск").clicked() {
                        self.query.zeroize();
                        self.message = None;
                    }
                    return;
                }
                let (title, hint) = match self.filter {
                    Filter::Folder(PROXY) => (
                        "Прокси пока нет",
                        "Добавьте прокси, чтобы выбрать его в разделе «Сеть».",
                    ),
                    Filter::Folder(_) => (
                        "В этой папке пока нет аккаунтов",
                        "Нажмите «Добавить», чтобы создать аккаунт в этой папке.",
                    ),
                    _ => (
                        "Аккаунтов пока нет",
                        "Добавьте аккаунт, чтобы выбирать его при запуске скрипта.",
                    ),
                };
                ui.label(RichText::new(title).font(chrome::bold(ui, 16.)));
                ui.weak(hint);
            });
            return;
        }

        let selected = self.current.as_ref().and_then(|current| {
            visible
                .iter()
                .position(|&i| self.entries[i].id == current.id)
        });
        let viewport = (ui.available_height() - 12.).max(156.);
        let page = (viewport / ROW_HEIGHT).floor() as usize;
        let focus = std::mem::take(&mut self.focus_row);
        let scroll = std::mem::take(&mut self.scroll_to_current);
        let mut list = egui::ScrollArea::vertical()
            .id_salt("vault-entries")
            .max_height(viewport)
            .auto_shrink([false, true]);
        if changed {
            list = list.vertical_scroll_offset(0.);
        } else if let Some(index) = selected.filter(|_| scroll) {
            let top = index as f32 * ROW_HEIGHT;
            let id = ui.make_persistent_id(egui::Id::new("vault-entries"));
            let offset = egui::scroll_area::State::load(ui.ctx(), id)
                .unwrap_or_default()
                .offset
                .y;
            list = list.vertical_scroll_offset(
                offset.clamp((top + 230. - viewport).max(0.).min(top), top),
            );
        }

        list.show(ui, |ui| {
            chrome::surface().inner_margin(0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.;
                for (index, &entry_index) in visible.iter().enumerate() {
                    let open = selected == Some(index);
                    let top = ui.next_widget_position().y;
                    if !open
                        && (top + ROW_HEIGHT < ui.clip_rect().top()
                            || top > ui.clip_rect().bottom())
                    {
                        ui.add_space(ROW_HEIGHT);
                        continue;
                    }
                    let entry = &self.entries[entry_index];
                    let response = ui
                        .push_id(&entry.id, |ui| {
                            let arrow = if open { "⌄" } else { "›" };
                            let hint = if entry.folder == PROXY {
                                arrow.into()
                            } else {
                                format!("{}     {arrow}", FOLDERS[entry.folder].1)
                            };
                            let row = egui::Button::selectable(
                                open,
                                RichText::new(&entry.title).font(chrome::bold(ui, 14.)),
                            )
                            .right_text(RichText::new(hint).color(chrome::colors().muted))
                            .min_size(egui::vec2(ui.available_width(), ROW_HEIGHT))
                            .stroke(egui::Stroke::NONE)
                            .truncate();
                            ui.add(row).on_hover_cursor(egui::CursorIcon::PointingHand)
                        })
                        .inner;
                    if index > 0 {
                        ui.painter().hline(
                            response.rect.x_range(),
                            response.rect.top(),
                            egui::Stroke::new(1_f32, chrome::colors().line),
                        );
                    }
                    if focus && open {
                        response.request_focus();
                    }
                    if response.has_focus()
                        && !egui::Popup::is_any_open(ui.ctx())
                        && !self.confirm_delete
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
                        if let Some(next) = next.filter(|&next| next != index) {
                            *action =
                                Some(Action::Navigate(self.entries[visible[next]].id.clone()));
                        }
                    }
                    if response.double_clicked()
                        || (response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        *action = Some(Action::Edit(entry.id.clone()));
                    } else if response.clicked() {
                        response.request_focus();
                        *action = Some(if open {
                            Action::Clear
                        } else {
                            Action::Select(entry.id.clone())
                        });
                    }
                    if open {
                        self.details(ui, action);
                    }
                }
            });
        });
    }

    fn details(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let Some(current) = &self.current else { return };
        let proxy = self.folder == PROXY;
        let (secret, revealed) = if proxy {
            (self.proxy_url.as_str(), &mut self.reveal_proxy)
        } else {
            (self.password.as_str(), &mut self.reveal_password)
        };
        egui::Frame::new().inner_margin(14).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.;
            egui::ScrollArea::vertical()
                .id_salt(("vault-details", self.generation))
                .max_height(154.)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let fields = [
                        ("Логин или почта", self.login.as_str(), false),
                        (
                            if proxy {
                                "Адрес прокси"
                            } else {
                                "Пароль"
                            },
                            secret,
                            true,
                        ),
                        ("Резервная почта", self.recovery_email.as_str(), false),
                        ("Ссылка на профиль", self.profile_url.as_str(), false),
                        ("Заметки", self.notes.as_str(), false),
                    ];
                    for (label, value, private) in fields {
                        if value.is_empty() {
                            continue;
                        }
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.set_width(158.);
                                ui.weak(label);
                            });
                            ui.add(
                                egui::Label::new(if private && !*revealed {
                                    "••••••••"
                                } else {
                                    value
                                })
                                .selectable(true)
                                .wrap(),
                            );
                        });
                    }
                });
            if let Err(message) = &current.plan {
                ui.colored_label(chrome::colors().error, message);
            }
            ui.add_space(4.);
            ui.horizontal_wrapped(|ui| {
                if current.plan == Ok(true) && ui.add(chrome::primary("Открыть скрипт")).clicked()
                {
                    *action = Some(Action::OpenPlan);
                }
                if ui.button("Изменить").clicked() {
                    *action = Some(Action::Edit(current.id.clone()));
                }
                if !secret.is_empty()
                    && ui
                        .button(if *revealed {
                            "Скрыть"
                        } else if proxy {
                            "Показать адрес"
                        } else {
                            "Показать пароль"
                        })
                        .clicked()
                {
                    *revealed = !*revealed;
                }
                if proxy {
                    if ui
                        .add(chrome::destructive("Удалить…").frame(false))
                        .clicked()
                    {
                        *action = Some(Action::RequestDelete);
                    }
                } else {
                    ui.menu_button("Ещё", |ui| {
                        if ui.button("Копировать ID").clicked() {
                            *action = Some(Action::CopyId);
                            ui.close();
                        }
                        if current.plan == Ok(false)
                            && ui
                                .add(chrome::destructive("Удалить…").frame(false))
                                .clicked()
                        {
                            *action = Some(Action::RequestDelete);
                            ui.close();
                        }
                    });
                }
            });
        });
    }

    fn delete_dialog(&self, ctx: &egui::Context) -> Option<Action> {
        let modal = chrome::modal("vault-delete").show(ctx, |ui| {
            ui.set_width(380.);
            ui.label(
                RichText::new(format!("Удалить «{}» навсегда?", self.title.as_str()))
                    .font(chrome::bold(ui, 17.)),
            );
            ui.label("Эта запись исчезнет из Хранилища.");
            ui.add_space(8.);
            ui.horizontal(|ui| {
                if ui.button("Отмена").clicked() {
                    return Some(Action::CancelDelete);
                }
                if ui.add(chrome::destructive("Удалить навсегда")).clicked() {
                    return Some(Action::Delete);
                }
                None
            })
            .inner
        });
        let close = modal.should_close();
        modal
            .inner
            .or_else(|| close.then_some(Action::CancelDelete))
    }

    fn form(&mut self, ui: &mut egui::Ui, action: &mut Option<Action>, store: Store<'_>) {
        let proxy = self.folder == PROXY;
        let caption = match (self.current.is_some(), proxy) {
            (true, true) => "Изменить прокси",
            (true, false) => "Изменить аккаунт",
            (false, true) => "Новый прокси",
            (false, false) => "Новый аккаунт",
        };
        chrome::toolbar(ui, |ui| {
            ui.label(RichText::new(caption).font(chrome::bold(ui, 19.)));
        });
        if matches!(store, Store::Demo(_)) {
            ui.weak("Демо · вводите только вымышленные данные.");
        }
        ui.add_space(6.);
        chrome::surface().show(ui, |ui| {
            ui.set_width(ui.available_width());
            let width = (ui.available_width() - 208.).clamp(170., 480.);
            let margin = egui::Margin::symmetric(8, 5);
            fn field(value: &mut String, width: f32) -> egui::TextEdit<'_> {
                egui::TextEdit::singleline(value)
                    .margin(egui::Margin::symmetric(8, 5))
                    .desired_width(width)
            }
            egui::Grid::new(("vault-form", self.generation))
                .num_columns(2)
                .min_col_width(158.)
                .spacing([12., 8.])
                .show(ui, |ui| {
                    if self.current.is_none() {
                        ui.label("Папка");
                        egui::ComboBox::from_id_salt("vault-folder")
                            .width(width)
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
                        ui.end_row();
                    } else if !proxy {
                        ui.label("Папка");
                        ui.label(FOLDERS[self.folder].1);
                        ui.end_row();
                    }
                    ui.label("Название");
                    let title = ui.add(field(&mut self.title, width).hint_text(if proxy {
                        "Например, Домашний"
                    } else {
                        "Например, Личный"
                    }));
                    if std::mem::take(&mut self.focus_title) {
                        title.request_focus();
                    }
                    self.dirty |= title.changed();
                    ui.end_row();
                    if !proxy {
                        ui.label("Логин или почта");
                        self.dirty |= ui.add(field(&mut self.login, width)).changed();
                        ui.end_row();
                    }
                    ui.label(if proxy {
                        "Адрес прокси"
                    } else {
                        "Пароль"
                    });
                    let (value, revealed) = if proxy {
                        (&mut self.proxy_url, &mut self.reveal_proxy)
                    } else {
                        (&mut self.password, &mut self.reveal_password)
                    };
                    ui.horizontal(|ui| {
                        self.dirty |= private_field(
                            ui,
                            self.generation,
                            value,
                            *revealed,
                            (width - 100.).max(90.),
                        );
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
                    });
                    ui.end_row();
                });
            ui.add_space(4.);
            egui::CollapsingHeader::new("Дополнительно")
                .id_salt(("vault-extra", self.generation))
                .default_open(
                    !self.notes.is_empty()
                        || !self.recovery_email.is_empty()
                        || !self.profile_url.is_empty(),
                )
                .show(ui, |ui| {
                    egui::Grid::new(("vault-extra-fields", self.generation))
                        .num_columns(2)
                        .min_col_width(140.)
                        .spacing([12., 8.])
                        .show(ui, |ui| {
                            if !proxy {
                                ui.label("Резервная почта");
                                self.dirty |=
                                    ui.add(field(&mut self.recovery_email, width)).changed();
                                ui.end_row();
                                ui.label("Ссылка на профиль");
                                self.dirty |= ui.add(field(&mut self.profile_url, width)).changed();
                                ui.end_row();
                            }
                            ui.label("Заметки");
                            self.dirty |= ui
                                .add(
                                    egui::TextEdit::multiline(&mut *self.notes)
                                        .margin(margin)
                                        .desired_rows(2)
                                        .desired_width(width),
                                )
                                .changed();
                            ui.end_row();
                        });
                });
            self.status(ui);
            ui.add_space(6.);
            chrome::toolbar(ui, |ui| {
                if ui.add(chrome::primary("Сохранить")).clicked() {
                    *action = Some(Action::Save);
                }
                if ui.button("Отмена").clicked() {
                    *action = Some(self.cancel_action());
                }
            });
        });
    }

    fn cancel_action(&self) -> Action {
        self.current
            .as_ref()
            .map(|c| &c.id)
            .or(self.previous_selection.as_ref())
            .map_or(Action::Clear, |id| Action::Select(id.clone()))
    }

    fn apply(&mut self, action: Action, store: Store<'_>, ctx: &egui::Context) {
        if let Action::Folder(index) = &action {
            if self.current.is_some() {
                return;
            }
            if (*index == PROXY) == (self.folder == PROXY) {
                self.folder = *index;
                self.mask();
                return;
            }
        }
        if let Action::Edit(id) = &action {
            if self.current.as_ref().is_some_and(|c| c.id == *id) {
                self.editing = true;
                self.focus_title = true;
                self.mask();
                self.message = None;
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
            self.mask();
            return;
        }
        match action {
            Action::Folder(i) => {
                let previous = self.previous_selection.take();
                self.clear_form();
                self.previous_selection = previous;
                self.editing = true;
                self.focus_title = true;
                self.folder = i;
                self.message = None;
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
                Ok(()) => {
                    self.scroll_to_current = true;
                    self.message = None;
                }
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
            Action::RequestDelete => {
                self.mask();
                self.confirm_delete = !self.editing
                    && !self.dirty
                    && self.current.as_ref().is_some_and(|c| c.plan == Ok(false));
            }
            Action::Delete => {
                if std::mem::take(&mut self.confirm_delete) && !self.editing && !self.dirty {
                    self.delete(store);
                }
            }
            Action::CancelDelete => self.confirm_delete = false,
            Action::Clear => {
                self.clear_form();
                self.message = None;
            }
            Action::CopyId => {
                if let Some(current) = self.current.as_ref().filter(|_| self.folder != PROXY) {
                    ctx.copy_text(current.id.clone());
                    self.message = Some((false, "ID скопирован.".into()));
                }
            }
            Action::OpenPlan => {
                self.mask();
                if !self.editing && !self.dirty && self.refresh_plan(store) == Some(true) {
                    self.open_plan = self.current.as_ref().map(|c| c.id.clone());
                } else {
                    self.message = Some((true, "У аккаунта больше нет активного скрипта.".into()));
                }
            }
        }
    }

    fn refresh_plan(&mut self, store: Store<'_>) -> Option<bool> {
        let current = self.current.as_mut()?;
        current.plan = if self.folder == PROXY {
            Ok(false)
        } else {
            store.has_plan(&current.id)
        };
        current.plan.as_ref().ok().copied()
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
        self.mask();
        let mut row = match store {
            Store::Disk(p) => vault::get(p, id),
            Store::Demo(d) => d.borrow().get(id),
        }?;
        let result = self.fill(&row, id);
        clear_strings(&mut row);
        result?;
        self.refresh_plan(store);
        Ok(())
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
            plan: Ok(false),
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
                if self.filter != Filter::Accounts || self.folder == PROXY {
                    self.filter = Filter::Folder(self.folder);
                }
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
        // Между открытием записи и подтверждением мог появиться новый план.
        match self.refresh_plan(store) {
            Some(false) => {}
            Some(true) => {
                self.message = Some((true, "Аккаунт используется в скрипте.".into()));
                return;
            }
            None => return,
        }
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
        self.open_plan = None;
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
            e.change_filter(Filter::Accounts);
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
    assert!(matches!(editor.filter, Filter::Accounts));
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
    next.apply(Action::RequestDelete, store, &ctx);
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
