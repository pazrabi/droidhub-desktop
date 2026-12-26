use eframe::egui;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::{collections::BTreeMap, path::Path, time::Duration};
use zeroize::Zeroizing;
const MODES: [&str; 4] = ["vless_cascade", "http_proxy", "socks5_proxy", "direct"];
fn mode_label(mode: &str) -> &str {
    match mode {
        "vless_cascade" => "Каскад (V2Box)",
        "http_proxy" => "HTTP-прокси",
        "socks5_proxy" => "SOCKS5-прокси",
        "direct" => "Без прокси (напрямую)",
        _ => "Неизвестный режим",
    }
}
const DB: &str = "Не удалось открыть или изменить базу сети";
const CHANGED: &str = "Привязка изменилась. Загрузите её заново.";
type Result<T> = std::result::Result<T, &'static str>;
#[derive(Default, PartialEq, Eq)]
struct Row {
    slot: String,
    mode: String,
    cascade: String,
    country: String,
    secrets: [Zeroizing<String>; 3],
    stamp: String,
}
fn read(c: &Connection, s: &str) -> Result<Option<Row>> {
    if !c.table_exists(None, "phone_bindings").map_err(|_| DB)? {
        return Ok(None);
    }
    c.query_row("SELECT slot_name,mode,cascade_id,expected_country,endpoint,vless_uri,rotation_url,updated_at FROM phone_bindings WHERE serial=?",[s],|r|Ok(Row{slot:r.get(0)?,mode:r.get(1)?,cascade:r.get(2)?,country:r.get(3)?,secrets:[Zeroizing::new(r.get(4)?),Zeroizing::new(r.get(5)?),Zeroizing::new(r.get(6)?)],stamp:r.get(7)?})).optional().map_err(|_|DB)
}
#[derive(Default)]
struct Draft {
    serial: String,
    display_name: String,
    original: Option<Row>,
    edit: Row,
    clear: [bool; 3],
    confirm: bool,
    auto_apply: bool,
    cascades: Vec<(String, String)>,
    picker: Option<(usize, Vec<(String, Zeroizing<String>)>)>,
    profile_name: String,
    profiles: Vec<(String, Zeroizing<String>)>,
    profile_message: Option<&'static str>,
}
impl Draft {
    fn load(path: &Path, s: &str) -> Result<Self> {
        let mut cascades = vec![(String::new(), "(По умолчанию — активный)".to_owned())];
        let original = if path.try_exists().map_err(|_| DB)? {
            let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|_| DB)?;
            c.busy_timeout(Duration::from_millis(200)).map_err(|_| DB)?;
            if c.table_exists(None, "cascade_profiles").map_err(|_| DB)? {
                let mut stmt=c.prepare("SELECT id,name,expected_country FROM cascade_profiles ORDER BY is_active DESC,name COLLATE NOCASE").map_err(|_|DB)?;
                let rows = stmt
                    .query_map([], |r| {
                        let name: String = r.get(1)?;
                        let country: String = r.get(2)?;
                        Ok((
                            r.get(0)?,
                            format!(
                                "{name} [{}]",
                                if country.is_empty() { "—" } else { &country }
                            ),
                        ))
                    })
                    .map_err(|_| DB)?;
                for row in rows {
                    cascades.push(row.map_err(|_| DB)?);
                }
            }
            read(&c, s)?
        } else {
            None
        };
        let mut edit = Row {
            mode: "vless_cascade".into(),
            ..Default::default()
        };
        if let Some(r) = &original {
            edit.slot = r.slot.clone();
            edit.mode = r.mode.clone();
            edit.cascade = r.cascade.clone();
            edit.country = r.country.clone();
        }
        Ok(Self {
            serial: s.into(),
            display_name: s.into(),
            auto_apply: true,
            cascades,
            original,
            edit,
            ..Default::default()
        })
    }
    fn saved_profiles(&mut self, ui: &mut egui::Ui, dir: &Path) {
        use droidhub_core::proxy;
        ui.weak("Сохранённые адреса HTTP без учётных данных. Выбор заполняет только поле адреса в черновике.");
        ui.horizontal_wrapped(|ui| {
            if ui.button("Загрузить адреса").clicked() {
                self.profiles.clear();
                self.profile_message = None;
                match proxy::saved(dir) {
                    Ok(items) if items.is_empty() => {
                        self.profile_message = Some("Нет сохранённых адресов")
                    }
                    Ok(items) => self.profiles = items,
                    Err(e) => self.profile_message = Some(e),
                }
            }
            if !self.profiles.is_empty() {
                egui::ComboBox::from_id_salt("saved-http-proxy")
                    .selected_text("Выбрать адрес")
                    .show_ui(ui, |ui| {
                        for (name, value) in &self.profiles {
                            if ui.selectable_label(false, name).clicked() {
                                self.edit.secrets[0] = value.clone();
                                self.clear[0] = false;
                                self.profile_message =
                                    Some("Адрес подставлен. Сохраните привязку отдельно.");
                            }
                        }
                    });
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.profile_name)
                    .hint_text("Имя адреса")
                    .char_limit(60),
            );
            if ui
                .add_enabled(
                    !self.clear[0] && !self.edit.secrets[0].is_empty(),
                    egui::Button::new("Запомнить адрес"),
                )
                .clicked()
            {
                self.profile_message = Some(
                    match proxy::save(dir, &self.profile_name, &self.edit.secrets[0]) {
                        Ok(()) => {
                            self.profiles.clear();
                            self.profile_name.clear();
                            "Адрес сохранён. Обновите список адресов."
                        }
                        Err(e) => e,
                    },
                );
            }
        });
        if let Some(msg) = self.profile_message {
            ui.label(msg);
        }
    }
    fn write(&self, path: &Path, delete: bool) -> Result<()> {
        let r = &self.edit;
        if self.serial.trim().is_empty()
            || (!delete
                && (!MODES.contains(&r.mode.as_str())
                    || [&r.slot, &r.country, &r.cascade]
                        .into_iter()
                        .chain(r.secrets.iter().map(|x| &**x))
                        .any(|v| v.len() > 8192 || v.chars().any(char::is_control))))
        {
            return Err("Проверьте значения полей");
        }
        let mut c = Connection::open(path).map_err(|_| DB)?;
        c.busy_timeout(Duration::from_millis(200)).map_err(|_| DB)?;
        let tx = c
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| DB)?;
        if read(&tx, &self.serial)? != self.original {
            return Err(CHANGED);
        }
        if delete {
            if self.original.is_none() {
                return Err(CHANGED);
            }
            tx.execute("DELETE FROM phone_bindings WHERE serial=?", [&self.serial])
                .map_err(|_| DB)?;
        } else {
            if !r.cascade.trim().is_empty()
                && !tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM cascade_profiles WHERE id=?)",
                        [r.cascade.trim()],
                        |row| row.get::<_, bool>(0),
                    )
                    .unwrap_or(false)
            {
                return Err("Нет профиля с таким ID");
            }
            tx.execute_batch("CREATE TABLE IF NOT EXISTS phone_bindings(serial TEXT PRIMARY KEY,slot_name TEXT NOT NULL,mode TEXT NOT NULL,cascade_id TEXT NOT NULL,endpoint TEXT NOT NULL,vless_uri TEXT NOT NULL,expected_country TEXT NOT NULL,rotation_url TEXT NOT NULL,updated_at TEXT NOT NULL)").map_err(|_|DB)?;
            let value = |i: usize| {
                if self.clear[i] {
                    ""
                } else if !r.secrets[i].trim().is_empty() {
                    r.secrets[i].trim()
                } else {
                    self.original.as_ref().map_or("", |o| o.secrets[i].as_str())
                }
            };
            let stamp =
                super::profiles::stamp_after(self.original.as_ref().map_or("", |o| &o.stamp));
            tx.execute("INSERT INTO phone_bindings(serial,slot_name,mode,cascade_id,endpoint,vless_uri,expected_country,rotation_url,updated_at) VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(serial) DO UPDATE SET slot_name=excluded.slot_name,mode=excluded.mode,cascade_id=excluded.cascade_id,endpoint=excluded.endpoint,vless_uri=excluded.vless_uri,expected_country=excluded.expected_country,rotation_url=excluded.rotation_url,updated_at=excluded.updated_at",params![self.serial,r.slot.trim(),r.mode,r.cascade.trim(),value(0),value(1),r.country.trim().to_uppercase(),value(2),stamp]).map_err(|_|DB)?;
        }
        tx.commit().map_err(|_| DB)
    }
}
#[derive(Default)]
pub struct Bindings {
    draft: Option<Draft>,
    message: String,
    pub(super) saved: bool,
    pub(super) auto_apply_serial: Option<String>,
}
impl Bindings {
    pub(super) fn is_open(&self) -> bool {
        self.draft.is_some()
    }

    pub(super) fn open_named(&mut self, path: &Path, serial: &str, display_name: &str) {
        *self = Self::default();
        match Draft::load(path, serial) {
            Ok(mut d) => {
                d.display_name = display_name.to_owned();
                self.draft = Some(d);
            }
            Err(e) => self.message = e.into(),
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, path: &Path, selected: &BTreeMap<String, String>) {
        if self.draft.is_none() {
            if !self.message.is_empty() {
                ui.weak(&self.message);
            }
            return;
        }
        let Some(serial) = selected.keys().next() else {
            self.draft = None;
            return;
        };
        if self.draft.as_ref().is_some_and(|d| d.serial != *serial) {
            self.draft = None;
            return;
        }

        let mut close_modal = false;
        let mut action: Option<bool> = None;

        let modal = super::chrome::modal("network-binding-modal").show(ui.ctx(), |ui| {
            ui.set_width(540.);
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) && !egui::Popup::is_any_open(ui.ctx())
            {
                close_modal = true;
                return;
            }
            let Some(d) = self.draft.as_mut() else {
                return;
            };
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Настройка сети · {}", d.display_name))
                        .font(super::chrome::bold(ui, 17.)),
                );
                super::chrome::trailing(ui, |ui| {
                    ui.weak(&d.serial);
                });
            });
            ui.add_space(6.);
            ui.separator();
            ui.add_space(6.);

            egui::ScrollArea::vertical()
                .max_height((ui.ctx().screen_rect().height() - 210.).max(180.))
                .show(ui, |ui| {
                    egui::Grid::new(("binding-fields", &d.serial))
                        .num_columns(2)
                        .spacing([14., 8.])
                        .show(ui, |ui| {
                            ui.label("Способ подключения");
                            egui::ComboBox::from_id_salt("network-mode")
                                .width(310.)
                                .selected_text(mode_label(&d.edit.mode))
                                .show_ui(ui, |ui| {
                                    for mode in MODES {
                                        if ui
                                            .selectable_value(
                                                &mut d.edit.mode,
                                                mode.into(),
                                                mode_label(mode),
                                            )
                                            .changed()
                                        {
                                            d.picker = None;
                                        }
                                    }
                                });
                            ui.end_row();

                            if d.edit.mode != "direct" {
                                ui.label("Каскад / сервер");
                                let current = d
                                    .cascades
                                    .iter()
                                    .find(|(id, _)| id == &d.edit.cascade)
                                    .map(|(_, label)| label.as_str())
                                    .unwrap_or("Каскад удалён");
                                egui::ComboBox::from_id_salt("network-cascade")
                                    .width(310.)
                                    .selected_text(current)
                                    .show_ui(ui, |ui| {
                                        for (id, label) in &d.cascades {
                                            ui.selectable_value(
                                                &mut d.edit.cascade,
                                                id.clone(),
                                                label,
                                            );
                                        }
                                    });
                                ui.end_row();
                            }

                            ui.label("Слот (метка)");
                            ui.add(
                                egui::TextEdit::singleline(&mut d.edit.slot)
                                    .hint_text("Например, phone-01")
                                    .desired_width(310.),
                            );
                            ui.end_row();

                            ui.label("Ожидаемая страна");
                            ui.vertical(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut d.edit.country)
                                        .hint_text("DE, GB, FR, NL, US или ANY_FOREIGN")
                                        .desired_width(310.),
                                );
                                ui.add_space(3.);
                                ui.horizontal_wrapped(|ui| {
                                    for code in
                                        ["RU", "DE", "GB", "FR", "NL", "BG", "US", "ANY_FOREIGN"]
                                    {
                                        let active =
                                            d.edit.country.trim().eq_ignore_ascii_case(code);
                                        if ui
                                            .selectable_label(
                                                active,
                                                egui::RichText::new(code).size(11.5),
                                            )
                                            .clicked()
                                        {
                                            d.edit.country = code.to_owned();
                                        }
                                    }
                                    if !d.edit.country.is_empty()
                                        && ui.small_button("Очистить").clicked()
                                    {
                                        d.edit.country.clear();
                                    }
                                });
                            });
                            ui.end_row();
                        });

                    ui.add_space(8.);
                    ui.weak("Секретные поля: пустое поле сохраняет прежнее значение.");
                    ui.add_space(4.);
                    for (i, label, hint) in [
                        (0usize, "Адрес прокси (host:port)", "Например, 1.2.3.4:8080"),
                        (
                            1usize,
                            "Персональная vless:// ссылка",
                            "Оставьте пустым для шаблона каскада",
                        ),
                        (2usize, "Ссылка смены IP (опционально)", "https://…"),
                    ] {
                        if (i == 0
                            && !matches!(d.edit.mode.as_str(), "http_proxy" | "socks5_proxy"))
                            || (i == 1 && d.edit.mode != "vless_cascade")
                        {
                            continue;
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.label(label);
                        });
                        ui.horizontal(|ui| {
                            ui.add_enabled(
                                !d.clear[i],
                                egui::TextEdit::singleline(&mut *d.edit.secrets[i])
                                    .password(true)
                                    .hint_text(hint)
                                    .desired_width(320.),
                            );
                            ui.checkbox(&mut d.clear[i], "Очистить");
                            if i < 2
                                && d.edit.mode != "socks5_proxy"
                                && ui.button("Из Хранилища…").clicked()
                            {
                                let file = super::history::storage_dir().join("vault.dhv");
                                d.picker = None;
                                self.message.clear();
                                match droidhub_core::vault::proxy_choices(&file, i == 1) {
                                    Ok(items) if items.is_empty() => {
                                        self.message = if i == 0 {
                                            "Нет HTTP-прокси без авторизации в формате host:port."
                                        } else {
                                            "Нет сохранённых ссылок vless:// с адресом и портом."
                                        }
                                        .into()
                                    }
                                    Ok(items) => d.picker = Some((i, items)),
                                    Err(error) => self.message = error,
                                }
                            }
                        });
                        ui.add_space(4.);
                    }
                    let mut picked: Option<(usize, Zeroizing<String>)> = None;
                    let mut close_picker = false;
                    if let Some((index, items)) = &d.picker {
                        let idx = *index;
                        super::chrome::surface().inner_margin(8).show(ui, |ui| {
                            ui.strong(if idx == 0 {
                                "HTTP-прокси из Хранилища"
                            } else {
                                "VLESS из Хранилища"
                            });
                            egui::ScrollArea::vertical()
                                .id_salt("network-vault-picker")
                                .max_height(130.)
                                .show(ui, |ui| {
                                    for (title, value) in items {
                                        if ui.button(title).clicked() {
                                            picked = Some((idx, value.clone()));
                                            close_picker = true;
                                        }
                                    }
                                });
                            if ui.button("Закрыть список").clicked() {
                                close_picker = true;
                            }
                        });
                    }
                    if let Some((idx, value)) = picked {
                        d.edit.secrets[idx] = value;
                        d.clear[idx] = false;
                    }
                    if close_picker {
                        d.picker = None;
                    }
                    if d.edit.mode == "http_proxy" {
                        if let Some(dir) = path.parent() {
                            ui.collapsing("Сохранённые адреса HTTP", |ui| {
                                d.saved_profiles(ui, dir)
                            });
                        }
                    }

                    if d.edit.mode != "socks5_proxy" {
                        ui.add_space(6.);
                        super::chrome::labeled_checkbox(
                            ui,
                            true,
                            &mut d.auto_apply,
                            "Сразу применить и проверить на телефоне",
                        );
                    }

                    if d.original.is_some() {
                        ui.add_space(8.);
                        ui.collapsing(
                            "Опасная зона · удаление привязки",
                            |ui| {
                                ui.checkbox(&mut d.confirm, "Подтверждаю удаление привязки");
                                if d.confirm
                                    && ui
                                        .add(super::chrome::destructive("Удалить привязку"))
                                        .clicked()
                                {
                                    action = Some(true);
                                }
                            },
                        );
                    }
                });

            if !self.message.is_empty() {
                ui.add_space(4.);
                ui.colored_label(super::chrome::colors().error, &self.message);
            }

            ui.add_space(10.);
            ui.separator();
            ui.add_space(8.);
            super::chrome::trailing(ui, |ui| {
                let save_label = if d.auto_apply && d.edit.mode != "socks5_proxy" {
                    "Сохранить и применить"
                } else {
                    "Сохранить"
                };
                if ui.add(super::chrome::primary(save_label)).clicked() {
                    action = Some(false);
                }
                if ui.button("Отмена").clicked() {
                    close_modal = true;
                }
            });
        });

        if close_modal || modal.should_close() {
            *self = Self::default();
            return;
        }
        if let Some(delete) = action {
            let d = self.draft.as_ref().unwrap();
            let auto_apply = !delete && d.auto_apply && d.edit.mode != "socks5_proxy";
            let serial_for_apply = d.serial.clone();
            match d.write(path, delete) {
                Ok(()) => {
                    self.draft = None;
                    self.saved = true;
                    self.auto_apply_serial = auto_apply.then_some(serial_for_apply);
                    self.message.clear();
                }
                Err(e) => self.message = e.into(),
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("network");
        let mut a = Draft::load(&p, "a").unwrap();
        assert!(!p.exists());
        let b = Draft::load(&p, "a").unwrap();
        a.edit.secrets[1].push_str("fixture");
        a.write(&p, false).unwrap();
        assert_eq!(b.write(&p, false), Err(CHANGED));
        let mut a = Draft::load(&p, "a").unwrap();
        a.edit.country = " gb ".into();
        a.write(&p, false).unwrap();
        assert_eq!(a.write(&p, true), Err(CHANGED));
        let mut a = Draft::load(&p, "a").unwrap();
        let row = a.original.as_ref().unwrap();
        assert_eq!(row.country, "GB");
        assert_eq!(*row.secrets[1], "fixture");
        a.clear[1] = true;
        a.write(&p, false).unwrap();
        let a = Draft::load(&p, "a").unwrap();
        assert!(a.original.as_ref().unwrap().secrets[1].is_empty());
        a.write(&p, true).unwrap();
        assert!(Draft::load(&p, "a").unwrap().original.is_none());
    }
    #[test]
    fn reject_missing_profile() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("network");
        let mut a = Draft::load(&p, "a").unwrap();
        a.edit.cascade = "missing".into();
        assert!(a.write(&p, false).is_err());
        assert!(Draft::load(&p, "a").unwrap().original.is_none());
    }
}

#[test]
fn binding_editor_lists_named_cascades_and_preserves_choice() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE cascade_profiles(id TEXT,name TEXT,expected_country TEXT,is_active INTEGER);
      INSERT INTO cascade_profiles VALUES ('1','London','GB',0),('2','Sofia','BG',1);",
    )
    .unwrap();
    let mut draft = Draft::load(&path, "a").unwrap();
    assert_eq!(draft.edit.mode, "vless_cascade");
    assert_eq!(draft.cascades[1], ("2".into(), "Sofia [BG]".into()));
    draft.edit.cascade = "1".into();
    draft.write(&path, false).unwrap();
    assert_eq!(Draft::load(&path, "a").unwrap().edit.cascade, "1");
}
