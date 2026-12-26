//! Локальные имена устройств и группы для нативного интерфейса DroidHub.
//!
//! Отдельный JSON-файл версии 1:
//!
//! ```json
//! {"version":1,"aliases":{"SERIAL":"Имя"},"groups":{"Группа":["SERIAL"]}}
//! ```
//!
//! Запись атомарная (tempfile + persist). Перед изменением берётся
//! sidecar-блокировка `<файл>.lock` (`File::try_lock`), после блокировки
//! содержимое сверяется со снимком, чтобы не затереть чужие правки.
//! Повреждённый файл никогда не перезаписывается автоматически.

use eframe::egui::{self, RichText};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, TryLockError},
    io,
    path::{Path, PathBuf},
};

const VERSION: u64 = 1;
const MAX_ALIAS_CHARS: usize = 60;
const MAX_SERIAL_CHARS: usize = 256;
const MAX_GROUP_NAME_CHARS: usize = 256;
const MAX_GROUPS: usize = 1000;
const MAX_SERIALS_PER_GROUP: usize = 1000;
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
const ALL_DEVICES: &str = "Все устройства";

/// Снимок содержимого файла для проверки устаревших правок.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: usize,
    hash: u64,
}

impl Stamp {
    fn of(bytes: &[u8]) -> Self {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        Self {
            len: bytes.len(),
            hash,
        }
    }
}

#[derive(Clone, Default)]
struct State {
    aliases: BTreeMap<String, String>,
    groups: BTreeMap<String, BTreeSet<String>>,
}

/// Локальные имена и группы устройств. `path = None` — демо-режим в памяти.
pub struct Organizer {
    path: Option<PathBuf>,
    state: State,
    stamp: Option<Stamp>,
    corrupt: Option<String>,
    filter: Option<String>,
    dialog: bool,
    chosen_group: Option<String>,
    create_name: String,
    rename_name: String,
    rename_source: Option<String>,
    confirm_delete: Option<String>,
    replacement: Option<(String, BTreeSet<String>)>,
    drafts: BTreeMap<String, String>,
    message: Option<(bool, String)>,
    edit_message: Option<(bool, String)>,
}

impl Organizer {
    pub fn new(path: Option<PathBuf>) -> Self {
        let mut organizer = Self {
            path,
            state: State::default(),
            stamp: None,
            corrupt: None,
            filter: None,
            dialog: false,
            chosen_group: None,
            create_name: String::new(),
            rename_name: String::new(),
            rename_source: None,
            confirm_delete: None,
            replacement: None,
            drafts: BTreeMap::new(),
            message: None,
            edit_message: None,
        };
        if organizer.path.is_some() {
            organizer.reload();
        }
        organizer
    }

    pub(super) fn memberships(&self, serial: &str) -> Vec<&str> {
        self.state
            .groups
            .iter()
            .filter(|(_, members)| members.contains(serial))
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// Сохранённое имя устройства или пустая строка.
    pub fn alias(&self, serial: &str) -> String {
        self.state.aliases.get(serial).cloned().unwrap_or_default()
    }

    /// Keep a phone's name stable when a filter hides its namesake.
    pub(super) fn phone_names<'a>(
        &self,
        rows: impl IntoIterator<Item = &'a Value>,
    ) -> BTreeMap<String, String> {
        let mut names = BTreeMap::new();
        let mut counts = BTreeMap::new();
        for row in rows {
            let Some(serial) = row["serial"].as_str() else {
                continue;
            };
            let name = self
                .state
                .aliases
                .get(serial)
                .map(String::as_str)
                .or_else(|| row["model"].as_str().filter(|s| !s.is_empty() && *s != "—"))
                .unwrap_or("Телефон");
            *counts.entry(name).or_insert(0) += 1;
            names.insert(serial.to_owned(), name.to_owned());
        }
        let mut suffixes = BTreeMap::new();
        for (serial, name) in &mut names {
            if name == "Телефон" || counts[name.as_str()] > 1 {
                let suffix = serial
                    .char_indices()
                    .rev()
                    .nth(3)
                    .map_or(serial.as_str(), |(i, _)| &serial[i..]);
                name.push_str(" · ");
                name.push_str(suffix);
                *suffixes.entry(name.clone()).or_insert(0) += 1;
            }
        }
        for (serial, name) in &mut names {
            if suffixes.get(name).is_some_and(|&n| n > 1) {
                if let Some((base, _)) = name.rsplit_once(" · ") {
                    *name = format!("{base} · {serial}");
                }
            }
        }
        names
    }

    pub(super) fn filtered(&self) -> bool {
        self.filter.is_some()
    }
    pub(super) fn managing(&self) -> bool {
        self.dialog
    }
    pub(super) fn clear_filter(&mut self) {
        self.filter = None;
    }

    /// Проходит ли устройство текущий фильтр групп.
    pub fn matches(&self, serial: &str) -> bool {
        match &self.filter {
            None => true,
            Some(name) => self
                .state
                .groups
                .get(name)
                .is_some_and(|group| group.contains(serial)),
        }
    }

    fn import_previous(&mut self, root: &Path) -> Result<(), String> {
        if self.path.is_none() || self.stamp.is_some() {
            return Err("Парк уже сохранён".into());
        }
        let mut merged = serde_json::json!({"version":1,"aliases":{},"groups":{}});
        let mut found = false;
        for key in ["aliases", "groups"] {
            if let Some(bytes) = read_bytes(&root.join(format!("device-{key}.json")))? {
                let data: Value = serde_json::from_slice(&bytes).map_err(|_| "Ошибка JSON")?;
                if data["version"] != 1 || !data[key].is_object() {
                    return Err("Неверный формат данных 1.0.60".into());
                }
                merged[key] = data[key].clone();
                found = true;
            }
        }
        if !found {
            return Err("Не найдены имена или группы Desktop".into());
        }
        let state = decode(merged.to_string().as_bytes())?;
        self.mutate(|current| {
            *current = state;
            Ok(())
        })
    }

    /// Компактная строка фильтра групп и кнопка управления группами.
    pub(super) fn active_members(&self) -> impl Iterator<Item = &str> {
        self.filter
            .as_ref()
            .and_then(|n| self.state.groups.get(n))
            .into_iter()
            .flatten()
            .map(String::as_str)
    }

    pub fn toolbar(
        &mut self,
        ui: &mut egui::Ui,
        selected: &BTreeSet<String>,
        marks: &super::park_selection::Marks,
    ) {
        if self
            .filter
            .as_ref()
            .is_some_and(|name| !self.state.groups.contains_key(name))
        {
            self.filter = None;
        }
        if self
            .chosen_group
            .as_ref()
            .is_some_and(|name| !self.state.groups.contains_key(name))
        {
            self.chosen_group = None;
        }
        ui.horizontal(|ui| {
            if !self.state.groups.is_empty() {
                let names: Vec<String> = self.state.groups.keys().cloned().collect();
                let mut chosen = self.filter.clone();
                let combo_w = (ui.available_width() - 96.).clamp(96., 160.);
                egui::ComboBox::from_id_salt("organizer-filter")
                    .width(combo_w)
                    .truncate()
                    .selected_text(self.filter.as_deref().unwrap_or(ALL_DEVICES))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut chosen, None, ALL_DEVICES);
                        for name in &names {
                            ui.selectable_value(&mut chosen, Some(name.clone()), name.as_str());
                        }
                    });
                if chosen != self.filter {
                    ui.ctx().request_repaint();
                    self.filter = chosen;
                    self.message = None;
                }
            }
            if ui.button("Группы…").clicked() {
                self.chosen_group = self
                    .filter
                    .clone()
                    .or_else(|| self.state.groups.keys().next().cloned());
                self.dialog = true;
            }
            if let Some(name) = self.filter.clone() {
                let count = self.state.groups.get(&name).map_or(0, |group| group.len());
                ui.weak(format!("{count}"));
            }
        });
        if let Some((error, text)) = &self.message {
            ui.label(RichText::new(text.as_str()).small().color(if *error {
                crate::chrome::colors().error
            } else {
                crate::chrome::colors().good
            }));
        }
        self.manage(ui.ctx(), selected, marks);
    }

    /// Поле имени выбранного устройства с сохранением и очисткой.
    pub fn edit_alias(&mut self, ui: &mut egui::Ui, serial: &str, focus: bool) {
        if focus {
            self.edit_message = None;
        }
        let mut draft = self
            .drafts
            .get(serial)
            .cloned()
            .unwrap_or_else(|| self.alias(serial));
        ui.horizontal_wrapped(|ui| {
            ui.label("Имя");
            let response = ui.add(
                egui::TextEdit::singleline(&mut draft)
                    .hint_text("Имя телефона")
                    .desired_width((ui.available_width() - 12.).clamp(90., 170.)),
            );
            if focus {
                response.request_focus();
            }
            if response.changed() {
                self.drafts.insert(serial.to_owned(), draft.clone());
            }
            if ui.button("Сохранить").clicked() {
                match self.set_alias(serial, Some(&draft)) {
                    Ok(()) => {
                        self.drafts
                            .insert(serial.to_owned(), draft.trim().to_owned());
                        self.edit_message = Some((false, "Имя сохранено".into()));
                    }
                    Err(error) => self.edit_message = Some((true, error)),
                }
            }
            if ui.button("Вернуть имя модели").clicked() {
                match self.set_alias(serial, None) {
                    Ok(()) => {
                        draft.clear();
                        self.drafts.insert(serial.to_owned(), String::new());
                        self.edit_message = Some((false, "Вернули имя модели".into()));
                    }
                    Err(error) => self.edit_message = Some((true, error)),
                }
            }
        });
        if let Some((error, text)) = &self.edit_message {
            ui.label(RichText::new(text.as_str()).small().color(if *error {
                crate::chrome::colors().error
            } else {
                crate::chrome::colors().good
            }));
        }
    }

    fn reload(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        match load(&path) {
            Ok((state, stamp)) => {
                self.state = state;
                self.stamp = stamp;
                self.corrupt = None;
                self.message = None;
                self.edit_message = None;
                self.replacement = None;
                self.drafts.clear();
                self.chosen_group = None;
                self.rename_source = None;
                self.rename_name.clear();
                self.confirm_delete = None;
                if self
                    .filter
                    .as_ref()
                    .is_some_and(|name| !self.state.groups.contains_key(name))
                {
                    self.filter = None;
                }
            }
            Err(error) => {
                self.corrupt = Some(error.clone());
                self.message = Some((true, error));
            }
        }
    }

    fn mutate(
        &mut self,
        change: impl FnOnce(&mut State) -> Result<(), String>,
    ) -> Result<(), String> {
        let backup = self.state.clone();
        if let Err(error) = change(&mut self.state) {
            self.state = backup;
            return Err(error);
        }
        if let Err(error) = self.commit() {
            self.state = backup;
            return Err(error);
        }
        Ok(())
    }

    fn commit(&mut self) -> Result<(), String> {
        if let Some(error) = &self.corrupt {
            return Err(format!("Файл повреждён, запись остановлена: {error}"));
        }
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        let bytes = encode(&self.state)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err("Файл достиг предельного размера".into());
        }
        let parent = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        fs::create_dir_all(&parent)
            .map_err(|error| format!("Не удалось создать папку: {error}"))?;
        let _lock = Lock::acquire(&path)?;
        let current = read_bytes(&path)?;
        let fresh = match (&self.stamp, &current) {
            (None, None) => true,
            (Some(stamp), Some(data)) => *stamp == Stamp::of(data),
            _ => false,
        };
        if !fresh {
            return Err("Файл изменён другим процессом. Нажмите «Перечитать»".into());
        }
        let mut temp = tempfile::NamedTempFile::new_in(&parent)
            .map_err(|error| format!("Не удалось создать временный файл: {error}"))?;
        use std::io::Write as _;
        temp.write_all(&bytes)
            .map_err(|error| format!("Не удалось записать файл: {error}"))?;
        temp.as_file()
            .sync_all()
            .map_err(|error| format!("Не удалось сохранить файл: {error}"))?;
        temp.persist(&path)
            .map_err(|error| format!("Не удалось заменить файл: {}", error.error))?;
        self.stamp = Some(Stamp::of(&bytes));
        Ok(())
    }

    fn set_alias(&mut self, serial: &str, alias: Option<&str>) -> Result<(), String> {
        validate_serial(serial)?;
        let value = alias.map(normalize_alias).transpose()?;
        self.mutate(|state| {
            match value {
                Some(value) => {
                    state.aliases.insert(serial.to_owned(), value);
                }
                None => {
                    state.aliases.remove(serial);
                }
            }
            Ok(())
        })
    }

    fn create_group(&mut self, name: &str, serials: &BTreeSet<String>) -> Result<(), String> {
        let name = name.trim().to_owned();
        validate_group_name(&name)?;
        if serials.is_empty() {
            return Err("Отметьте устройства для группы".into());
        }
        if serials.len() > MAX_SERIALS_PER_GROUP {
            return Err("В группе слишком много устройств".into());
        }
        for serial in serials {
            validate_serial(serial)?;
        }
        self.mutate(|state| {
            if state.groups.len() >= MAX_GROUPS {
                return Err("Достигнут лимит сохранённых групп".into());
            }
            if state
                .groups
                .keys()
                .any(|existing| existing.to_lowercase() == name.to_lowercase())
            {
                return Err(format!("Группа «{name}» уже существует"));
            }
            state.groups.insert(name.clone(), serials.clone());
            Ok(())
        })
    }

    fn rename_group(&mut self, old: &str, new: &str) -> Result<(), String> {
        let new = new.trim().to_owned();
        validate_group_name(&new)?;
        let old = old.trim().to_owned();
        self.mutate(|state| {
            let key = state
                .groups
                .keys()
                .find(|key| key.to_lowercase() == old.to_lowercase())
                .cloned()
                .ok_or_else(|| format!("Группа «{old}» не найдена"))?;
            if new.to_lowercase() != key.to_lowercase()
                && state
                    .groups
                    .keys()
                    .any(|existing| existing.to_lowercase() == new.to_lowercase())
            {
                return Err("Группа с таким названием уже существует".into());
            }
            let serials = state
                .groups
                .remove(&key)
                .ok_or_else(|| format!("Группа «{old}» не найдена"))?;
            state.groups.insert(new.clone(), serials);
            Ok(())
        })
    }

    fn delete_group(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim().to_owned();
        self.mutate(|state| {
            if let Some(key) = state
                .groups
                .keys()
                .find(|key| key.to_lowercase() == name.to_lowercase())
                .cloned()
            {
                state.groups.remove(&key);
            }
            Ok(())
        })
    }

    fn add_serials(&mut self, name: &str, serials: &BTreeSet<String>) -> Result<(), String> {
        if serials.is_empty() {
            return Err("Отметьте устройства".into());
        }
        for serial in serials {
            validate_serial(serial)?;
        }
        self.mutate(|state| {
            let group = state
                .groups
                .get_mut(name)
                .ok_or_else(|| format!("Группа «{name}» не найдена"))?;
            let merged: BTreeSet<String> = group.union(serials).cloned().collect();
            if merged.len() > MAX_SERIALS_PER_GROUP {
                return Err("В группе слишком много устройств".into());
            }
            *group = merged;
            Ok(())
        })
    }

    fn remove_serials(&mut self, name: &str, serials: &BTreeSet<String>) -> Result<(), String> {
        if serials.is_empty() {
            return Err("Отметьте устройства".into());
        }
        self.mutate(|state| {
            let group = state
                .groups
                .get_mut(name)
                .ok_or_else(|| format!("Группа «{name}» не найдена"))?;
            for serial in serials {
                group.remove(serial);
            }
            if group.is_empty() {
                return Err("Нельзя оставить группу пустой".into());
            }
            Ok(())
        })
    }

    fn replace_members(&mut self, name: &str, selected: &BTreeSet<String>) -> Result<(), String> {
        if selected.is_empty() || selected.len() > MAX_SERIALS_PER_GROUP {
            return Err("Проверьте количество отмеченных телефонов".into());
        }
        for serial in selected {
            validate_serial(serial)?;
        }
        self.mutate(|state| {
            *state.groups.get_mut(name).ok_or("Группа не найдена")? = selected.clone();
            Ok(())
        })
    }

    fn manage(
        &mut self,
        ctx: &egui::Context,
        selected: &BTreeSet<String>,
        marks: &super::park_selection::Marks,
    ) {
        if !self.dialog {
            return;
        }
        let mut open = true;
        let modal = crate::chrome::modal("saved-groups").show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 64.).clamp(480., 660.));
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Группы телефонов").font(crate::chrome::bold(ui, 18.)),
                );
                crate::chrome::trailing(ui, |ui| {
                    if ui
                        .add_sized([28., 28.], egui::Button::new("×").frame(false))
                        .on_hover_text("Закрыть · Esc")
                        .clicked()
                    {
                        open = false;
                    }
                });
            });
            ui.add_space(6.);
            egui::ScrollArea::vertical()
                .max_height((ctx.screen_rect().height() - 180.).clamp(220., 420.))
                .show(ui, |ui| {
                    self.manage_body(ui, selected, marks);
                });
            ui.add_space(8.);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Закрыть").clicked() {
                    open = false;
                }
            });
        });
        if modal.should_close() {
            open = false;
        }
        self.dialog &= open && !ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if !self.dialog {
            self.confirm_delete = None;
            self.replacement = None;
        }
    }
    fn manage_body(
        &mut self,
        ui: &mut egui::Ui,
        selected: &BTreeSet<String>,
        marks: &super::park_selection::Marks,
    ) {
        if self.path.is_some()
            && self.stamp.is_none()
            && ui.button("Импорт из 1.0.60").on_hover_text("Скопировать имена и группы из прежней версии. Исходные файлы останутся без изменений.").clicked()
        {
            self.message = Some(match self.import_previous(&droidhub_core::paths::desktop_import_dir()) {
                Ok(()) => (false, "Имена и группы скопированы".into()),
                Err(e) => (true, e),
            });
        }
        if self.path.is_none() {
            ui.colored_label(crate::chrome::colors().warning, "В памяти");
        }
        if let Some(error) = self.corrupt.clone() {
            ui.colored_label(
                crate::chrome::colors().error,
                format!("Файл повреждён: {error}"),
            );
            if ui.button("Перечитать").clicked() {
                self.reload();
            }
            ui.separator();
        }

        if self
            .chosen_group
            .as_ref()
            .is_some_and(|name| !self.state.groups.contains_key(name))
        {
            self.chosen_group = None;
        }
        let mut remove = None;
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(215., 158.),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.strong("Группы");
                    egui::ScrollArea::vertical()
                        .id_salt("group-list")
                        .max_height(145.)
                        .show(ui, |ui| {
                            for name in self.state.groups.keys() {
                                let chosen = self.chosen_group.as_ref() == Some(name);
                                if ui
                                    .add_sized(
                                        [210., 25.],
                                        egui::Button::selectable(chosen, name).truncate(),
                                    )
                                    .on_hover_text(name)
                                    .clicked()
                                {
                                    self.chosen_group = Some(name.clone());
                                }
                            }
                            if self.state.groups.is_empty() {
                                ui.weak("Отметьте телефоны в списке, затем создайте группу.");
                            }
                        });
                },
            );
            ui.add_space(6.);
            ui.vertical(|ui| {
                ui.strong("Состав выбранной группы");
                ui.horizontal(|ui| {
                    ui.add_sized([184., 20.], egui::Label::new("Имя / Модель"));
                    ui.add_sized([180., 20.], egui::Label::new("ID (Serial)"));
                });
                egui::ScrollArea::vertical()
                    .id_salt("organizer-members")
                    .max_height(120.)
                    .show(ui, |ui| {
                        if let Some(group) = self
                            .chosen_group
                            .as_ref()
                            .and_then(|name| self.state.groups.get(name))
                        {
                            for serial in group {
                                let alias = self.alias(serial);
                                let model = marks.model(serial);
                                let title = if !alias.is_empty() {
                                    alias.as_str()
                                } else if !model.is_empty() {
                                    model
                                } else {
                                    serial.as_str()
                                };
                                ui.horizontal(|ui| {
                                    ui.add_sized([184., 24.], egui::Label::new(title).truncate())
                                        .on_hover_text(title);
                                    ui.add_sized(
                                        [180., 24.],
                                        egui::Label::new(RichText::new(serial).monospace())
                                            .truncate(),
                                    )
                                    .on_hover_text(serial);
                                    if ui
                                        .small_button("×")
                                        .on_hover_text("Убрать из группы")
                                        .clicked()
                                    {
                                        remove = Some(serial.clone());
                                    }
                                });
                            }
                        }
                    });
            });
        });
        if self
            .replacement
            .as_ref()
            .is_some_and(|(name, ids)| Some(name) != self.chosen_group.as_ref() || ids != selected)
        {
            self.replacement = None;
        }
        if self.rename_source != self.chosen_group {
            self.replacement = None;
            self.rename_source = self.chosen_group.clone();
            self.rename_name = self.chosen_group.clone().unwrap_or_default();
            self.confirm_delete = None;
        }

        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Новая группа").strong());
            ui.weak(format!("Отмечено телефонов — {}", selected.len()));
        });
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.create_name)
                    .hint_text("Название группы")
                    .desired_width(190.0),
            );
            let ready = !self.create_name.trim().is_empty() && !selected.is_empty();
            if ui
                .add_enabled(ready, egui::Button::new("Создать группу"))
                .clicked()
            {
                let name = self.create_name.clone();
                match self.create_group(&name, selected) {
                    Ok(()) => {
                        let name = name.trim().to_owned();
                        self.filter = Some(name.clone());
                        self.chosen_group = Some(name.clone());
                        self.rename_source = Some(name.clone());
                        self.rename_name = name;
                        self.create_name.clear();
                        self.confirm_delete = None;
                        self.message = Some((false, "Группа создана".into()));
                    }
                    Err(error) => self.message = Some((true, error)),
                }
            }
        });

        let Some(name) = self.chosen_group.clone() else {
            if let Some((error, text)) = &self.message {
                ui.label(RichText::new(text.as_str()).small().color(if *error {
                    crate::chrome::colors().error
                } else {
                    crate::chrome::colors().good
                }));
            }
            ui.weak("Выберите группу или создайте новую.");
            return;
        };
        ui.separator();
        let count = self.state.groups.get(&name).map_or(0, |group| group.len());
        ui.horizontal(|ui| {
            ui.label(RichText::new(name.as_str()).strong());
            ui.weak(format!("Телефонов в группе — {count}"));
        });

        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.rename_name)
                    .hint_text("Новое название")
                    .desired_width(170.0),
            );
            let ready = !self.rename_name.trim().is_empty() && self.rename_name.trim() != name;
            if ui
                .add_enabled(ready, egui::Button::new("Переименовать"))
                .clicked()
            {
                let new_name = self.rename_name.clone();
                match self.rename_group(&name, &new_name) {
                    Ok(()) => {
                        let new_name = new_name.trim().to_owned();
                        if self.filter.as_deref() == Some(name.as_str()) {
                            self.filter = Some(new_name.clone());
                        }
                        self.chosen_group = Some(new_name.clone());
                        self.rename_source = Some(new_name.clone());
                        self.rename_name = new_name;
                        self.message = Some((false, "Группа переименована".into()));
                    }
                    Err(error) => self.message = Some((true, error)),
                }
            }
        });

        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    !selected.is_empty(),
                    egui::Button::new(format!("Добавить отмеченные ({})", selected.len())),
                )
                .clicked()
            {
                match self.add_serials(&name, selected) {
                    Ok(()) => self.message = Some((false, "Устройства добавлены".into())),
                    Err(error) => self.message = Some((true, error)),
                }
            }
            if ui
                .add_enabled(!selected.is_empty(), egui::Button::new("Убрать отмеченные"))
                .clicked()
            {
                match self.remove_serials(&name, selected) {
                    Ok(()) => self.message = Some((false, "Устройства убраны".into())),
                    Err(error) => self.message = Some((true, error)),
                }
            }
        });

        if self.chosen_group.as_ref() != Some(&name) {
            return;
        }
        if self.replacement.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "Заменить состав группы «{name}» на отмеченные телефоны ({})?",
                    selected.len()
                ));
                if ui.button("Заменить состав").clicked() {
                    self.replacement = None;
                    self.message = Some(match self.replace_members(&name, selected) {
                        Ok(()) => (false, "Состав группы обновлён".into()),
                        Err(e) => (true, e),
                    });
                }
                if ui.button("Отмена").clicked() {
                    self.replacement = None;
                }
            });
        } else if ui
            .add_enabled(!selected.is_empty(), egui::Button::new("Изменить состав…"))
            .clicked()
        {
            self.confirm_delete = None;
            self.replacement = Some((name.clone(), selected.clone()));
        }
        if let Some(serial) = remove {
            let single: BTreeSet<String> = [serial].into_iter().collect();
            match self.remove_serials(&name, &single) {
                Ok(()) => self.message = Some((false, "Устройство убрано".into())),
                Err(error) => self.message = Some((true, error)),
            }
        }

        ui.separator();
        if self.confirm_delete.as_deref() == Some(name.as_str()) {
            ui.horizontal(|ui| {
                ui.colored_label(
                    crate::chrome::colors().error,
                    format!("Удалить группу «{name}»?"),
                );
                if ui.add(crate::chrome::destructive("Удалить")).clicked() {
                    match self.delete_group(&name) {
                        Ok(()) => {
                            if self.filter.as_deref() == Some(name.as_str()) {
                                self.filter = None;
                            }
                            self.chosen_group = None;
                            self.confirm_delete = None;
                            self.message = Some((false, format!("Группа «{name}» удалена")));
                        }
                        Err(error) => self.message = Some((true, error)),
                    }
                }
                if ui.button("Отмена").clicked() {
                    self.confirm_delete = None;
                }
            });
        } else if ui
            .add(crate::chrome::destructive("Удалить группу"))
            .clicked()
        {
            self.replacement = None;
            self.confirm_delete = Some(name.clone());
        }

        if let Some((error, text)) = &self.message {
            ui.label(RichText::new(text.as_str()).small().color(if *error {
                crate::chrome::colors().error
            } else {
                crate::chrome::colors().good
            }));
        }
    }
}

struct Lock {
    file: File,
}

impl Lock {
    fn acquire(target: &Path) -> Result<Self, String> {
        let path = lock_path(target);
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| format!("Не удалось открыть файл блокировки: {error}"))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { file }),
            Err(TryLockError::WouldBlock) => {
                Err("Файл занят другим процессом. Попробуйте ещё раз".into())
            }
            Err(error) => Err(format!("Не удалось заблокировать файл: {error}")),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn lock_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

fn load(path: &Path) -> Result<(State, Option<Stamp>), String> {
    let Some(bytes) = read_bytes(path)? else {
        return Ok((State::default(), None));
    };
    let state = decode(&bytes)?;
    Ok((state, Some(Stamp::of(&bytes))))
}

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Не удалось прочитать файл: {error}")),
    };
    if metadata.len() > MAX_FILE_BYTES as u64 {
        return Err("Файл слишком большой".into());
    }
    fs::read(path)
        .map(Some)
        .map_err(|error| format!("Не удалось прочитать файл: {error}"))
}

fn encode(state: &State) -> Result<Vec<u8>, String> {
    let mut root = Map::new();
    root.insert("version".into(), Value::from(VERSION));

    let mut aliases = Map::new();
    for (serial, alias) in &state.aliases {
        validate_serial(serial)?;
        aliases.insert(serial.clone(), Value::String(normalize_alias(alias)?));
    }
    root.insert("aliases".into(), Value::Object(aliases));

    if state.groups.len() > MAX_GROUPS {
        return Err("Достигнут лимит сохранённых групп".into());
    }
    let mut groups = Map::new();
    for (name, serials) in &state.groups {
        validate_group_name(name)?;
        if serials.is_empty() || serials.len() > MAX_SERIALS_PER_GROUP {
            return Err("Неверный состав группы".into());
        }
        let mut list = Vec::with_capacity(serials.len());
        for serial in serials {
            validate_serial(serial)?;
            list.push(Value::String(serial.clone()));
        }
        groups.insert(name.clone(), Value::Array(list));
    }
    root.insert("groups".into(), Value::Object(groups));

    serde_json::to_vec(&Value::Object(root))
        .map_err(|error| format!("Не удалось подготовить JSON: {error}"))
}

fn decode(bytes: &[u8]) -> Result<State, String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|error| format!("Файл не является JSON: {error}"))?;
    let root = value
        .as_object()
        .ok_or_else(|| "Ожидался объект JSON".to_owned())?;
    if root
        .keys()
        .any(|key| !matches!(key.as_str(), "version" | "aliases" | "groups"))
    {
        return Err("Неизвестные поля в файле".into());
    }
    match root.get("version") {
        Some(Value::Number(version)) if version.as_u64() == Some(VERSION) => {}
        _ => return Err("Неизвестная версия файла".into()),
    }

    let mut state = State::default();
    if let Some(value) = root.get("aliases") {
        let aliases = value
            .as_object()
            .ok_or_else(|| "Поле aliases должно быть объектом".to_owned())?;
        for (serial, alias) in aliases {
            validate_serial(serial)?;
            let alias = alias
                .as_str()
                .ok_or_else(|| "Имя устройства должно быть строкой".to_owned())?;
            state
                .aliases
                .insert(serial.clone(), normalize_alias(alias)?);
        }
    }
    if let Some(value) = root.get("groups") {
        let groups = value
            .as_object()
            .ok_or_else(|| "Поле groups должно быть объектом".to_owned())?;
        if groups.len() > MAX_GROUPS {
            return Err("Слишком много групп".into());
        }
        for (name, serials) in groups {
            validate_group_name(name)?;
            if state
                .groups
                .keys()
                .any(|existing| existing.to_lowercase() == name.to_lowercase())
            {
                return Err("Повторяющееся название группы".into());
            }
            let list = serials
                .as_array()
                .ok_or_else(|| "Состав группы должен быть списком".to_owned())?;
            if list.is_empty() || list.len() > MAX_SERIALS_PER_GROUP {
                return Err("Неверный состав группы".into());
            }
            let mut set = BTreeSet::new();
            for serial in list {
                let serial = serial
                    .as_str()
                    .ok_or_else(|| "Серийный номер должен быть строкой".to_owned())?;
                validate_serial(serial)?;
                if !set.insert(serial.to_owned()) {
                    return Err("Повтор в составе группы".into());
                }
            }
            state.groups.insert(name.clone(), set);
        }
    }
    Ok(state)
}

fn normalize_alias(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("Имя устройства не может быть пустым".into());
    }
    if trimmed.chars().count() > MAX_ALIAS_CHARS {
        return Err(format!("Имя длиннее {MAX_ALIAS_CHARS} символов"));
    }
    if !valid_text(trimmed) {
        return Err("Имя содержит недопустимые символы".into());
    }
    Ok(trimmed.to_owned())
}

fn validate_serial(serial: &str) -> Result<(), String> {
    if serial.is_empty() {
        return Err("Пустой серийный номер".into());
    }
    if serial.chars().count() > MAX_SERIAL_CHARS {
        return Err("Серийный номер слишком длинный".into());
    }
    if serial.contains('\n') || serial.contains('\r') {
        return Err("Серийный номер содержит перевод строки".into());
    }
    if serial.contains(':') {
        return Err("Сетевой адрес не поддерживается".into());
    }
    if serial.starts_with("emulator-") {
        return Err("Эмулятор не поддерживается".into());
    }
    if !valid_text(serial) {
        return Err("Серийный номер содержит недопустимые символы".into());
    }
    Ok(())
}

fn validate_group_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.trim() != name {
        return Err("Название группы не должно быть пустым или с пробелами по краям".into());
    }
    if name.chars().count() > MAX_GROUP_NAME_CHARS {
        return Err(format!("Название длиннее {MAX_GROUP_NAME_CHARS} символов"));
    }
    if !valid_text(name) {
        return Err("Название содержит недопустимые символы".into());
    }
    Ok(())
}

fn valid_text(value: &str) -> bool {
    !value.is_empty() && value.chars().all(printable)
}

fn printable(c: char) -> bool {
    if c.is_control() {
        return false;
    }
    if c.is_whitespace() && c != ' ' {
        return false;
    }
    !matches!(
        c,
        '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(name);
        (dir, path)
    }

    fn set(serials: &[&str]) -> BTreeSet<String> {
        serials.iter().map(|serial| (*serial).to_owned()).collect()
    }

    #[test]
    fn roundtrip() {
        let (_dir, path) = temp_path("devices.json");
        let mut organizer = Organizer::new(Some(path.clone()));
        organizer.set_alias("A001", Some("  Телефон  ")).unwrap();
        organizer
            .create_group("Офис", &set(&["A001", "A002"]))
            .unwrap();
        assert_eq!(organizer.alias("A001"), "Телефон");
        organizer.filter = Some("Офис".into());
        assert!(organizer.matches("A002"));
        assert!(!organizer.matches("A003"));

        let stored: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored["version"], 1);
        assert_eq!(stored["aliases"]["A001"], "Телефон");
        assert_eq!(stored["groups"]["Офис"][0], "A001");

        let reloaded = Organizer::new(Some(path));
        assert_eq!(reloaded.alias("A001"), "Телефон");
        assert_eq!(reloaded.alias("A003"), "");
        assert!(reloaded.state.groups["Офис"].contains("A001"));
        assert!(reloaded.state.groups["Офис"].contains("A002"));
        assert!(reloaded.matches("A001"));
    }

    #[test]
    fn group_before_first_scan_is_visible_but_never_becomes_a_usb_binding() {
        let (_dir, path) = temp_path("groups.json");
        let mut writer = Organizer::new(Some(path.clone()));
        writer.create_group("Офис", &set(&["A", "B"])).unwrap();
        writer.set_alias("B", Some("Запасной")).unwrap();
        let mut reader = Organizer::new(Some(path));
        reader.filter = Some("Офис".into());
        let mut marks = super::super::park_selection::Marks::default();
        marks.include_group(reader.active_members());
        let parked = marks.missing(&[]);
        assert_eq!(parked.len(), 2);
        assert!(parked
            .iter()
            .all(|r| r["status"] == "offline" && r.get("transport").is_none()));
        assert_eq!(marks.seen_at("A"), "—");
        assert_eq!(reader.alias("B"), "Запасной");
        let mut selected = BTreeMap::new();
        marks.mark(&mut selected, "A", None, true);
        let mut workspace = super::super::picker::Workspace::default();
        marks.launch(&mut workspace, &[], &selected);
        assert!(workspace.targets.is_empty());
        assert_eq!(workspace.excluded["A"], "Нет связи");
        let rows = [
            serde_json::json!({"serial":"A","model":"Alpha","status":"ready","usb":"1","transport":"7"}),
        ];
        marks.observe(&rows, &mut selected);
        marks.include_group(reader.active_members());
        assert!(selected.is_empty());
        assert_eq!(marks.missing(&rows).len(), 1);
        assert_eq!(marks.model("A"), "Alpha");
        assert_ne!(marks.seen_at("A"), "—");
    }

    #[test]
    fn replacement_is_atomic_and_rejects_stale_or_invalid_input() {
        let (_dir, path) = temp_path("groups.json");
        let mut writer = Organizer::new(Some(path.clone()));
        writer.create_group("Офис", &set(&["A", "B"])).unwrap();
        let mut stale = Organizer::new(Some(path.clone()));
        for invalid in [set(&[]), set(&["a:1"])] {
            assert!(writer.replace_members("Офис", &invalid).is_err());
        }
        assert_eq!(writer.state.groups["Офис"], set(&["A", "B"]));
        writer.replace_members("Офис", &set(&["B", "C"])).unwrap();
        assert!(stale.replace_members("Офис", &set(&["D"])).is_err());
        assert_eq!(
            Organizer::new(Some(path)).state.groups["Офис"],
            set(&["B", "C"])
        );
    }

    #[test]
    fn corrupt_is_preserved() {
        let (_dir, path) = temp_path("devices.json");
        fs::write(&path, b"{not json").unwrap();
        let mut organizer = Organizer::new(Some(path.clone()));
        assert!(organizer.corrupt.is_some());
        assert!(organizer.set_alias("A001", Some("Имя")).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{not json".to_vec());

        fs::write(&path, br#"{"version":2,"aliases":{},"groups":{}}"#).unwrap();
        let organizer = Organizer::new(Some(path.clone()));
        assert!(organizer.corrupt.is_some());
        assert_eq!(
            fs::read(&path).unwrap(),
            br#"{"version":2,"aliases":{},"groups":{}}"#.to_vec()
        );
    }

    #[test]
    fn stale_write_is_rejected() {
        let (_dir, path) = temp_path("devices.json");
        let mut first = Organizer::new(Some(path.clone()));
        let mut second = Organizer::new(Some(path.clone()));
        second.set_alias("B001", Some("Второй")).unwrap();
        assert!(first.set_alias("A001", Some("Первый")).is_err());
        assert_eq!(first.alias("A001"), "");
        let reloaded = Organizer::new(Some(path));
        assert_eq!(reloaded.alias("B001"), "Второй");
    }

    #[test]
    fn locked_store_rejects_write() {
        let (_dir, path) = temp_path("devices.json");
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path(&path))
            .unwrap();
        assert!(lock.try_lock().is_ok());
        let mut organizer = Organizer::new(Some(path.clone()));
        assert!(organizer.set_alias("A001", Some("Имя")).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn validation() {
        assert!(normalize_alias("").is_err());
        assert!(normalize_alias("   ").is_err());
        assert!(normalize_alias(&"я".repeat(61)).is_err());
        assert!(normalize_alias("плохо\u{7}").is_err());
        assert!(normalize_alias("плохо\u{200b}").is_err());
        assert_eq!(normalize_alias("  Имя  ").unwrap(), "Имя");

        assert!(validate_serial("").is_err());
        assert!(validate_serial("192.168.0.1:5555").is_err());
        assert!(validate_serial("emulator-5554").is_err());
        assert!(validate_serial("A\nB").is_err());
        assert!(validate_serial("A001").is_ok());

        assert!(validate_group_name("").is_err());
        assert!(validate_group_name(" Группа").is_err());
        assert!(validate_group_name("Группа ").is_err());
        assert!(validate_group_name("Группа").is_ok());

        assert!(decode(br#"{"version":1,"aliases":{},"groups":{}}"#).is_ok());
        assert!(decode(br#"{"version":1,"aliases":{},"groups":{},"extra":1}"#).is_err());
        assert!(decode(br#"{"version":1,"aliases":{"A:1":"x"},"groups":{}}"#).is_err());
        assert!(decode(br#"{"version":1,"aliases":{},"groups":{" g":["A001"]}}"#).is_err());
        assert!(decode(br#"{"version":1,"aliases":{},"groups":{"g":["A001","A001"]}}"#).is_err());

        let (_dir, path) = temp_path("devices.json");
        let mut organizer = Organizer::new(Some(path));
        assert!(organizer.create_group("", &set(&["A001"])).is_err());
        assert!(organizer.create_group("Группа", &set(&[])).is_err());
        assert!(organizer
            .create_group("Группа", &set(&["host:5555"]))
            .is_err());
        organizer.create_group("Группа", &set(&["A001"])).unwrap();
        assert!(organizer.create_group("группа", &set(&["A002"])).is_err());
        assert!(organizer.remove_serials("Группа", &set(&["A001"])).is_err());
        assert!(organizer.state.groups["Группа"].contains("A001"));
    }
}

#[test]
fn import_preserves_original() {
    let tmp = tempfile::tempdir().unwrap();
    let old = tmp.path().join("device-aliases.json");
    let bytes = r#"{"version":1,"aliases":{"PHONE":"Основной"}}"#;
    fs::write(&old, bytes).unwrap();
    fs::write(
        tmp.path().join("device-groups.json"),
        r#"{"version":1,"groups":{"A":["PHONE"]}}"#,
    )
    .unwrap();
    let mut org = Organizer::new(Some(tmp.path().join("park.json")));
    org.import_previous(tmp.path()).unwrap();
    assert_eq!(org.alias("PHONE"), "Основной");
    assert!(org.state.groups["A"].contains("PHONE"));
    assert!(org.import_previous(tmp.path()).is_err());
    assert_eq!(fs::read_to_string(old).unwrap(), bytes);
}

#[test]
fn invalid_group_file_blocks_partial_import_and_allows_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("lab.json");
    let mut org = Organizer::new(Some(dest.clone()));
    fs::write(
        tmp.path().join("device-aliases.json"),
        r#"{"version":1,"aliases":{"A":"Стол"}}"#,
    )
    .unwrap();
    let groups = tmp.path().join("device-groups.json");
    fs::write(&groups, b"invalid").unwrap();
    assert!(org.import_previous(tmp.path()).is_err());
    assert!(org.alias("A").is_empty() && !dest.exists());
    fs::write(&groups, r#"{"version":1,"groups":{"A":["A"]}}"#).unwrap();
    org.import_previous(tmp.path()).unwrap();
    assert_eq!(Organizer::new(Some(dest)).alias("A"), "Стол");
}

#[test]
fn phone_names_distinguish_models_aliases_and_matching_suffixes() {
    let mut org = Organizer::new(None);
    org.set_alias("Tel01", Some("Работа")).unwrap();
    let rows = [
        serde_json::json!({"serial":"Tel01", "model":"Pixel"}),
        serde_json::json!({"serial":"Tel02", "model":"Pixel"}),
        serde_json::json!({"serial":"Tel03", "model":"Pixel"}),
        serde_json::json!({"serial":"AB1234", "model":"Galaxy"}),
        serde_json::json!({"serial":"CD1234", "model":"Galaxy"}),
        serde_json::json!({"serial":"X"}),
    ];
    let names = org.phone_names(&rows);
    assert_eq!(names["Tel01"], "Работа");
    assert_eq!(names["Tel02"], "Pixel · el02");
    assert_eq!(names["Tel03"], "Pixel · el03");
    assert_eq!(names["AB1234"], "Galaxy · AB1234");
    assert_eq!(names["CD1234"], "Galaxy · CD1234");
    assert_eq!(names["X"], "Телефон · X");
}
