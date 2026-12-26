#[path = "gateway_lab.rs"]
mod gateway_lab;
use super::{history, Park};
use eframe::egui;
use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc,
};

use super::chrome;
use egui::RichText;

#[derive(Default)]
pub(super) struct Preferences {
    last: usize,
    resume: bool,
    large: bool,
    disable_shortcuts: bool,
    error: bool,
}
impl Preferences {
    fn path() -> PathBuf {
        history::storage_dir().join("interface.json")
    }
    fn parse(data: &[u8]) -> Self {
        let v: serde_json::Value = serde_json::from_slice(data).unwrap_or_default();
        Self {
            last: v["last"]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .filter(|page| chrome::PRIMARY.contains(page))
                .unwrap_or_default(),
            resume: v["resume"] == true,
            large: v["large"] == true,
            disable_shortcuts: v["disable_shortcuts"] == true,
            error: false,
        }
    }
    pub(super) fn load() -> Self {
        std::fs::read(Self::path())
            .map(|b| Self::parse(&b))
            .unwrap_or_default()
    }
    fn save(&self) -> io::Result<()> {
        let dir = history::storage_dir();
        std::fs::create_dir_all(&dir)?;
        let mut f = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(
            &mut f,
            &serde_json::json!({
                "last":self.last,"resume":self.resume,"large":self.large,"disable_shortcuts":self.disable_shortcuts
            }),
        )?;
        f.persist(Self::path())?;
        Ok(())
    }
    pub(super) fn last(&self) -> usize {
        self.last
    }
    pub(super) fn initial_page(&self) -> usize {
        if self.resume {
            self.last
        } else {
            0
        }
    }
    pub(super) fn shortcuts(&self) -> bool {
        !self.disable_shortcuts
    }
    pub(super) fn remember(&mut self, page: usize, allowed: bool) {
        if self.last != page && chrome::PRIMARY.contains(&page) {
            self.last = page;
            if self.resume && allowed {
                self.error = self.save().is_err()
            }
        }
    }
    pub(super) fn apply(&self, ctx: &egui::Context) {
        chrome::sync_theme(ctx);
        let body = if self.large { 15.5 } else { 13.5 };
        if ctx
            .style()
            .text_styles
            .get(&egui::TextStyle::Body)
            .is_some_and(|f| f.size != body)
        {
            ctx.style_mut(|s| {
                for (key, size) in [
                    (egui::TextStyle::Body, body),
                    (egui::TextStyle::Button, body),
                    (egui::TextStyle::Small, body - 2.),
                    (egui::TextStyle::Heading, body + 5.5),
                ] {
                    s.text_styles.insert(key, egui::FontId::proportional(size));
                }
            });
        }
    }
}

#[derive(Default)]
pub(super) struct Dialogs {
    pub(super) preferences: Preferences,
    tab: usize,
    pub help: bool,
    lab: Option<gateway_lab::Lab>,
    topic: Option<usize>,
    backup: Backup,
    import: Import,
}

const HELP:[(&str,&str,usize);6]=[
 ("Первое подключение","В настройках Android откройте «О телефоне». Нажмите семь раз на номер сборки. В параметрах разработчика включите отладку по USB. Вставьте кабель с передачей данных и разрешите отладку только для своего компьютера. Телефон появится автоматически.",0),
 ("Телефон не появился","Разблокируйте телефон и проверьте запрос на разрешение отладки. Попробуйте другой кабель или разъём. Если пропали все телефоны, проверьте питание USB-концентратора. В диагностике можно проверить связь и подготовить отчёт.",6),
 ("Как управлять двумя телефонами","Отметьте оба телефона и откройте их экраны. Нажатие на изображение действует только на этот телефон. Перед общей командой проверьте список получателей. Ввод с клавиатуры идёт на выбранный телефон.",0),
 ("Почему скрипт ждёт","В «Скриптах» нажмите «Ждут» и выберите телефон. Задания в очереди видны внизу карточки. Нажмите «Наблюдать», чтобы открыть историю действий текущего сеанса. Для автоматического запуска следующих дней оставьте DroidHub открытым и отключите сон компьютера.",1),
 ("Как проверить интернет","Выберите телефон. Проверка внешнего IP обращается к api.country.is. Сервис увидит внешний IP телефона. Локальная диагностика не отправляет запросов этому сервису.",2),
 ("Как сохранить данные","В «Инструментах» откройте «Резервные копии». Дождитесь окончания заданий. Храните копию в защищённом месте. Для доступа к Хранилищу нужен исходный системный ключ.",11)
];

fn option(ui: &mut egui::Ui, title: &str, hint: &str) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 44.), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, title));
    let p = ui.painter();
    if response.hovered() || response.has_focus() {
        p.rect_filled(rect, 6, chrome::colors().hover);
    }
    let at = rect.left_center() + egui::vec2(8., 0.);
    p.text(
        at,
        egui::Align2::LEFT_CENTER,
        title,
        chrome::bold(ui, 14.5),
        chrome::colors().text,
    );
    p.text(
        rect.right_center() - egui::vec2(36., 0.),
        egui::Align2::RIGHT_CENTER,
        hint,
        egui::FontId::proportional(13.),
        chrome::colors().muted,
    );
    let pos = rect.right_center() - egui::vec2(14., 0.);
    p.add(egui::Shape::line(
        vec![
            pos + egui::vec2(-2., -4.),
            pos + egui::vec2(2., 0.),
            pos + egui::vec2(-2., 4.),
        ],
        egui::Stroke::new(1.5_f32, chrome::colors().muted),
    ));
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

fn group(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    chrome::surface().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.;
        body(ui);
    });
}

impl Dialogs {
    pub(super) fn lab_open(&self) -> bool {
        self.lab.is_some()
    }
    pub(super) fn page(&mut self, ui: &mut egui::Ui, park: &mut Park, allowed: bool) {
        let page = park.page;
        if page == 9 || page == 10 {
            ui.label(RichText::new(chrome::PAGES[page]).font(chrome::bold(ui, 20.)));
            ui.add_space(9.);
        }
        egui::ScrollArea::vertical()
            .id_salt(("utility-pane", page))
            .show(ui, |ui| {
                ui.set_width(ui.available_width().min(900.));
                ui.spacing_mut().item_spacing.y = 12.;
                match page {
                    9 => {
                        group(ui, |ui| {
                            if option(ui, "Экраны", "Живое управление экранами телефонов")
                            {
                                park.page = 4;
                            }
                            ui.separator();
                            if option(ui, "Список устройств", "Модели и сведения USB")
                            {
                                park.page = 7;
                            }
                            ui.separator();
                            if option(ui, "Хранилище", "Аккаунты и прокси")
                            {
                                park.page = 3;
                            }
                            ui.separator();
                            if option(ui, "Диагностика", "Проверка и отчёт")
                            {
                                park.setup.overview();
                                park.page = 6;
                            }
                        });
                        group(ui, |ui| {
                            if option(ui, "Резервные копии", "Создание и восстановление")
                            {
                                park.page = 11;
                            }
                            ui.separator();
                            if option(ui, "Сервер и стенд", "") {
                                park.page = 12;
                            }
                        });
                    }
                    10 => self.options(ui, park, allowed),
                    11 => {
                        if allowed {
                            group(ui, |ui| self.backup.show(ui));
                            if droidhub_core::paths::desktop_import_dir() != history::storage_dir()
                            {
                                group(ui, |ui| {
                                    ui.collapsing("Перенос из Desktop 1.0.60", |ui| {
                                        self.import.show(ui, park)
                                    });
                                });
                            }
                        } else {
                            ui.weak("Создание и восстановление копий доступны в обычном режиме.");
                        }
                    }
                    12 => group(ui, |ui| {
                        if option(ui, "Сервер DroidHub", "Удалённые телефоны")
                        {
                            park.page = 5;
                        }
                        ui.separator();
                        if option(ui, "Привязки телефонов", "USB и сервер")
                        {
                            park.page = 8;
                        }
                        ui.separator();
                        if option(ui, "Шлюз стенда", "Локальная проверка")
                        {
                            self.lab = Some(gateway_lab::Lab::new(2));
                        }
                    }),
                    _ => {}
                }
            });
    }
    fn options(&mut self, ui: &mut egui::Ui, park: &mut Park, allowed: bool) {
        chrome::segmented(
            ui,
            &mut self.tab,
            &[
                (0, "Основные", None),
                (1, "Клавиши", None),
                (2, "Дополнительно", None),
                (3, "О программе", None),
            ],
        );
        let prefs = &mut self.preferences;
        let mut changed = false;
        match self.tab {
            0 => {
                ui.weak("Запуск");
                group(ui, |ui| {
                    if allowed && cfg!(any(windows, target_os = "macos")) {
                        park.login.show(ui);
                        ui.separator();
                    }
                    chrome::toolbar(ui, |ui| {
                        ui.label("Начальный экран");
                        chrome::trailing(ui, |ui| {
                            changed |= chrome::segmented(
                                ui,
                                &mut prefs.resume,
                                &[(false, "Телефоны", None), (true, "Последний раздел", None)],
                            );
                        });
                    });
                });
                ui.weak("Внешний вид");
                group(ui, |ui| {
                    chrome::toolbar(ui, |ui| {
                        ui.label("Тема");
                        chrome::trailing(ui, chrome::appearance);
                    });
                    ui.separator();
                    chrome::toolbar(ui, |ui| {
                        ui.label("Размер текста");
                        chrome::trailing(ui, |ui| {
                            changed |= chrome::segmented(
                                ui,
                                &mut prefs.large,
                                &[(false, "Обычный", None), (true, "Крупный", None)],
                            );
                        });
                    });
                });
                if ui
                    .data(|d| d.get_temp::<bool>(egui::Id::new("appearance-write-error")))
                    .unwrap_or_default()
                {
                    ui.colored_label(chrome::colors().error, "Не удалось сохранить тему.");
                }
            }
            1 => {
                group(ui, |ui| {
                    let mut enabled = prefs.shortcuts();
                    if ui
                        .checkbox(&mut enabled, "Сочетания клавиш для навигации")
                        .changed()
                    {
                        prefs.disable_shortcuts = !enabled;
                        changed = true;
                    }
                    if enabled {
                        let prefix = if cfg!(target_os = "macos") {
                            "⌘"
                        } else {
                            "Ctrl +"
                        };
                        for (title, key) in [
                            ("Телефоны", "1"),
                            ("Скрипты", "2"),
                            ("Поиск в скриптах", "K"),
                            ("Экраны", "3"),
                            ("Сеть", "4"),
                            ("Инструменты", "5"),
                            ("Настройки", ","),
                        ] {
                            ui.separator();
                            chrome::toolbar(ui, |ui| {
                                ui.label(title);
                                chrome::trailing(ui, |ui| {
                                    ui.label(format!("{prefix} {key}"));
                                });
                            });
                        }
                    }
                });
            }
            2 => {
                if allowed {
                    group(ui, |ui| park.background.show(ui));
                    group(ui, |ui| park.tools.panel(ui, false));
                    group(ui, |ui| park.tools.inspector_panel(ui));
                } else {
                    ui.weak("Настройка USB и программ доступна в обычном режиме.");
                }
            }
            _ => {
                group(ui, |ui| {
                    ui.heading("DroidHub Desktop");
                    ui.label(format!("Версия {}", env!("CARGO_PKG_VERSION")));
                    ui.add_space(8.);
                    if ui.button("Паспорт сборки").clicked() {
                        park.passport = true;
                    }
                });
            }
        }
        if changed {
            if allowed {
                prefs.error = prefs.save().is_err();
            }
            prefs.apply(ui.ctx());
        }
        if prefs.error {
            ui.colored_label(
                chrome::colors().error,
                "Не удалось сохранить настройки на этом компьютере.",
            );
        }
    }
    pub(super) fn show(&mut self, ctx: &egui::Context, park: &mut Park, _allowed: bool) {
        self.import.poll(ctx, park);
        if let Some(lab) = &mut self.lab {
            if !lab.show(ctx) {
                self.lab = None;
            }
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F1)) && park.wizard.is_none() && !park.passport {
            self.help = true;
        }
        if !self.help {
            return;
        }
        let mut close = false;
        let mut go = None;
        let modal = chrome::modal("help-dialog").show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 96.).clamp(340., 610.));
            chrome::toolbar(ui, |ui| {
                ui.label(RichText::new("Справка").font(chrome::bold(ui, 19.)));
                chrome::trailing(ui, |ui| {
                    close = ui.button("×").on_hover_text("Закрыть").clicked()
                });
            });
            egui::ScrollArea::vertical()
                .max_height((ctx.screen_rect().height() - 140.).max(200.))
                .show(ui, |ui| {
                    for (i, &(heading, body, target)) in HELP.iter().enumerate() {
                        if option(
                            ui,
                            heading,
                            if self.topic == Some(i) {
                                "Свернуть"
                            } else {
                                ""
                            },
                        ) {
                            self.topic = if self.topic == Some(i) { None } else { Some(i) };
                        }
                        if self.topic == Some(i) {
                            ui.label(body);
                            if ui
                                .button(format!("Открыть «{}»", chrome::PAGES[target]))
                                .clicked()
                            {
                                go = Some(target);
                            }
                            ui.add_space(6.);
                        }
                        if i + 1 < HELP.len() {
                            ui.separator();
                        }
                    }
                });
        });
        if let Some(target) = go {
            if target == 6 {
                park.setup.overview();
            }
            park.page = target;
            close = true;
        }
        if close || modal.should_close() {
            self.help = false;
            self.topic = None;
        }
    }
}
#[derive(Default)]
struct Backup {
    restore: bool,
    source: String,
    dest: String,
    pending: Option<mpsc::Receiver<io::Result<serde_json::Value>>>,
    notice: String,
}
fn copy_data(
    restore: bool,
    src: &Path,
    dst: &Path,
    home: Option<PathBuf>,
) -> io::Result<serde_json::Value> {
    if !src.is_absolute() || !dst.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let parent = dst
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?
        .canonicalize()?;
    if parent.starts_with(src.canonicalize()?) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if restore {
        return droidhub_core::storage::restore(src, dst);
    }
    let organizer = home
        .ok_or(io::ErrorKind::NotFound)?
        .join(".droidhub-native.json");
    let additional = match organizer.symlink_metadata() {
        Ok(_) => Some(organizer.as_path()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    droidhub_core::storage::snapshot(src, dst, additional)
}
impl Backup {
    fn show(&mut self, ui: &mut egui::Ui) {
        if let Some(rx) = &self.pending {
            self.notice=match rx.try_recv(){
                Ok(Ok(v))=>format!("Готово · файлов {} · {}",v["file_count"],self.dest.trim()),
                Ok(Err(e)) if e.kind()==io::ErrorKind::AlreadyExists=>"Папка уже существует. Выберите новое имя.".into(),
                Err(mpsc::TryRecvError::Empty)=>{ui.spinner();ui.label("Копирование и проверка…");return;}
                _=>"Не удалось проверить и скопировать данные. Проверьте источник, права и свободное место.".into(),
            };
            self.pending = None;
        }
        let before = self.restore;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.restore, false, "Создать копию");
            ui.selectable_value(&mut self.restore, true, "Восстановить в новую папку");
        });
        if before != self.restore {
            self.notice.clear();
            self.dest.clear();
        }
        let src = if self.restore {
            ui.label("Папка с manifest.json. Текущий профиль останется на месте.");
            if ui.text_edit_singleline(&mut self.source).changed() {
                self.notice.clear();
            }
            PathBuf::from(self.source.trim())
        } else {
            ui.label("Завершите фоновые задания и дождитесь сохранения изменений. Копия содержит частные данные. Системные ключи остаются на компьютере.");
            let dir = history::storage_dir();
            ui.collapsing("Исходная папка", |ui| {
                ui.monospace(dir.display().to_string());
            });
            dir
        };
        ui.label("Новая папка вне источника");
        if ui
            .add(
                egui::TextEdit::singleline(&mut self.dest)
                    .desired_width(f32::INFINITY)
                    .hint_text("Полный путь"),
            )
            .changed()
        {
            self.notice.clear();
        }
        let dst = PathBuf::from(self.dest.trim());
        let restore = self.restore;
        if ui
            .add_enabled(
                src.is_absolute() && dst.is_absolute(),
                egui::Button::new(if restore {
                    "Проверить и восстановить"
                } else {
                    "Сохранить копию"
                }),
            )
            .clicked()
        {
            self.notice.clear();
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = tx.send(copy_data(restore, &src, &dst, std::env::home_dir()));
                ctx.request_repaint();
            });
        }
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
    }
}
#[test]
fn settings_backup_includes_aliases_and_preserves_live_profile() {
    use std::fs;
    let d = tempfile::tempdir().unwrap();
    let live = d.path().join("live");
    fs::create_dir(&live).unwrap();
    let org = d.path().join(".droidhub-native.json");
    fs::write(&org, r#"{"version":1,"aliases":{"a":"Phone"},"groups":{}}"#).unwrap();
    let copy = d.path().join("copy");
    let home = Some(d.path().to_owned());
    assert!(copy_data(false, &live, &live.join("nested"), home.clone()).is_err());
    assert_eq!(
        copy_data(false, &live, &copy, home).unwrap()["file_count"],
        1
    );
    assert!(copy_data(true, &copy, &live, None).is_err());
    let restored = d.path().join("restored");
    copy_data(true, &copy, &restored, None).unwrap();
    assert_eq!(
        fs::read(org).unwrap(),
        fs::read(restored.join(".droidhub-native.json")).unwrap()
    );
    assert_eq!(fs::read_dir(live).unwrap().count(), 0);
}

use droidhub_core::legacy_import::LegacyFile;
#[derive(Default)]
struct Import {
    pending: Option<mpsc::Receiver<(LegacyFile, Result<(), String>)>>,
    message: String,
}
impl Import {
    fn poll(&mut self, ctx: &egui::Context, park: &mut Park) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok((kind, result)) => {
                    self.pending = None;
                    self.message = match result {
                        Err(e) => e,
                        Ok(()) => {
                            if kind == LegacyFile::Network {
                                park.network.refresh_main();
                            }
                            format!("Файл {} скопирован и проверен.", kind.name())
                        }
                    };
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.message = "Импорт прерван. Проверьте данные.".into();
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ctx.request_repaint_after(std::time::Duration::from_millis(200));
                }
            }
        }
    }
    fn show(&mut self, ui: &mut egui::Ui, park: &mut Park) {
        ui.weak("Исходные файлы останутся на месте. Сетевая база содержит адреса и ключи подключений. Для проверки Хранилища может потребоваться Связка ключей.");
        if self.pending.is_some() {
            ui.spinner();
            return;
        }
        for (kind, title) in [
            (LegacyFile::Network, "Сеть и каскады"),
            (LegacyFile::Vault, "Хранилище"),
        ] {
            let exists = history::storage_dir()
                .join(kind.name())
                .symlink_metadata()
                .is_ok();
            let available = droidhub_core::paths::desktop_import_dir()
                .join(kind.name())
                .is_file();
            let reason = if exists {
                "В Rust Lab уже есть данные"
            } else if !available {
                "Нет исходного файла"
            } else if matches!(park.page, 2 | 3) {
                "Сначала вернитесь в Парк, чтобы не потерять черновик"
            } else {
                ""
            };
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        reason.is_empty() && self.pending.is_none(),
                        egui::Button::new(format!("Импортировать · {title}")),
                    )
                    .clicked()
                {
                    let (tx, rx) = mpsc::channel();
                    self.pending = Some(rx);
                    self.message.clear();
                    std::thread::spawn(move || {
                        let _ = tx.send((kind, kind.import()));
                    });
                    ui.ctx().request_repaint();
                }
                ui.weak(reason);
            });
        }
        ui.label(&self.message);
    }
}

#[test]
fn settings_preview_omits_usb_inventory_and_private_paths() {
    let ctx = egui::Context::default();
    let mut park = Park::default();
    park.tools.paths.adb = Some(PathBuf::from("private-tool-location"));
    let mut dialogs = Dialogs::default();
    park.page = 10;
    let draw = |dialogs: &mut Dialogs, park: &mut Park| {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1040., 620.),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| dialogs.page(ui, park, false));
            },
        )
    };
    draw(&mut dialogs, &mut park);
    let output = draw(&mut dialogs, &mut park);
    let texts: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.text()),
            _ => None,
        })
        .collect();
    assert!(texts.contains(&"Основные") && texts.contains(&"Начальный экран"));
    assert!(!texts.iter().any(|t| t.contains("private-tool-location")
        || t.contains("Список устройств")
        || t.contains("Скрипты")));
    assert!(park.pending.is_none());
}

#[test]
fn gateway_opens_from_server_tools() {
    let ctx = egui::Context::default();
    let mut park = Park::default();
    let mut dialogs = Dialogs::default();
    park.page = 12;
    let mut draw = |events| {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280., 900.),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| dialogs.page(ui, &mut park, false));
            },
        )
    };
    draw(vec![]);
    draw(vec![]);
    let pos = draw(vec![])
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Шлюз стенда" => {
                Some(t.pos + t.galley.size() * 0.5)
            }
            _ => None,
        })
        .expect("gateway shortcut");
    draw(vec![egui::Event::PointerMoved(pos)]);
    for pressed in [true, false] {
        draw(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }]);
    }
    assert!(dialogs.lab_open());
    assert_eq!(park.page, 12);
    assert!(park.pending.is_none());
}

#[test]
fn start_page_only_restores_a_primary_screen() {
    for page in [0, 1, 2, 4, 3, 6, 9, 10, 12, 10000000] {
        let text = serde_json::json!({"last":page,"resume":true}).to_string();
        let prefs = Preferences::parse(text.as_bytes());
        assert_eq!(
            prefs.initial_page(),
            if [0, 1, 2].contains(&page) { page } else { 0 }
        );
    }
    let mut prefs = Preferences::parse(b"not saved");
    assert_eq!(prefs.initial_page(), 0);
    assert!(prefs.shortcuts());
    prefs.remember(2, false);
    prefs.remember(10, false);
    assert_eq!(prefs.last(), 2);
    assert_eq!(prefs.initial_page(), 0);
}
