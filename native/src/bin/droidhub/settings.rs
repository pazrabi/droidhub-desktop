#[path = "gateway_lab.rs"]
mod gateway_lab;
use super::{history, Park};
use eframe::egui;
use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc,
};

#[derive(Default)]
pub(super) struct Dialogs {
    pub open: bool,
    pub(super) paths: bool,
    draft: Option<(String, String)>,
    inline_paths: Option<(String, String)>,
    inline_status: Option<(bool, String)>,
    path_error: Option<&'static str>,
    pub help: bool,
    lab: Option<gateway_lab::Lab>,
    topic: usize,
    backup: Backup,
    import: Import,
}
const HELP: [(&str, &str); 3] = [
    (
        "USB и утилиты",
        r#"1. Установите ADB и scrcpy

macOS · Homebrew
brew install android-platform-tools
brew install scrcpy

Windows · winget
winget install Google.PlatformTools
winget install Genymobile.scrcpy

Linux · Ubuntu
sudo apt install adb scrcpy

2. Подготовьте телефон

В разделе «О телефоне» нажмите семь раз на номер сборки. Откройте настройки разработчика и включите отладку по USB. Подключите кабель с передачей данных. Разрешите отладку только для своего компьютера.

3. Проверьте подключение

В «Настройках» проверьте пути к утилитам и запустите локальный ADB. Откройте мастер подключения USB. Если пропали все устройства, проверьте питание хаба и кабель.

В списке USB дважды щёлкните по серийному номеру для управления окном scrcpy. Для просмотра кадров в приложении достаточно ADB. Для H.264 нужен FFmpeg."#,
    ),
    (
        "Сеть и каскады",
        r#"1. Подключение Hub

Откройте «Настройки» и перейдите к подключению Hub. Для привязки выберите один USB-телефон в Парке и сверьте устройство на сервере. Непривязанные устройства отображаются отдельно.

2. Сеть и каскады

Во вкладке «Сеть» проверьте выбранный профиль и доступность его узлов. Сравните ожидаемую страну и фактическую сеть Android. Проверка внешнего IP передаёт адрес телефона сервису api.country.is.

3. После обрыва USB

Обновите список устройств. Перед повтором изменения проверьте фактические настройки телефона."#,
    ),
    (
        "Сценарии и Хранилище",
        r#"1. Парк устройств

Отметьте телефоны флажками. Двойной щелчок по строке готового устройства заменяет текущий выбор и открывает экран. Кнопка «Карточка» показывает подробности. R открывает поле имени, D — подготовку отчёта, C — параметры проверки, S — экран.

2. Сценарии

Выберите сценарий и параметры в «Скриптах». Проверьте состав телефонов и подтвердите запуск. В «Активных» можно запросить отмену. Закрытие окна не останавливает запущенный фоновый процесс.

В истории выберите запуск, чтобы посмотреть этапы и подготовить отчёт. Для повтора одной цели выберите исходный телефон в Парке.

3. Хранилище

Для доступа к зашифрованному файлу нужен исходный системный ключ macOS или Windows. Резервная копия может содержать серийные номера, сетевые параметры и историю. Храните её в защищённом месте. Для поддержки используйте предварительный просмотр отчёта USB."#,
    ),
];
impl Dialogs {
    pub(super) fn open_lab(&mut self) {
        self.lab = Some(gateway_lab::Lab::new(2));
    }
    pub(super) fn lab_open(&self) -> bool {
        self.lab.is_some()
    }
    pub(super) fn show(&mut self, ctx: &egui::Context, park: &mut Park, allowed: bool) {
        self.import.poll(ctx, park);
        if let Some(lab) = &mut self.lab {
            if !lab.show(ctx) {
                self.lab = None;
            }
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::F1)) && park.wizard.is_none() {
            self.help = true;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.help {
                self.help = false;
            } else {
                self.paths = false;
                self.open = false;
            }
        }
        if self.paths && allowed {
            let (adb, scrcpy) = self.draft.get_or_insert_with(|| {
                let display = |p: &Option<PathBuf>| {
                    p.as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                };
                (
                    display(&park.tools.paths.adb),
                    display(&park.tools.paths.scrcpy),
                )
            });
            let mut close = false;
            egui::Window::new("Настройка путей к утилитам")
                .open(&mut self.paths)
                .collapsible(false)
                .resizable(false)
                .default_width(568.)
                .show(ctx, |ui| {
                    for (name, input) in [("adb", &mut *adb), ("scrcpy", &mut *scrcpy)] {
                        ui.strong(format!("Путь к исполняемому файлу {name}:"));
                        ui.add(
                            egui::TextEdit::singleline(input)
                                .desired_width(f32::INFINITY)
                                .hint_text("Автопоиск"),
                        );
                        ui.add_space(6.);
                    }
                    if let Some(msg) = self.path_error {
                        ui.colored_label(egui::Color32::LIGHT_RED, msg);
                    }
                    if park.tools.busy() {
                        ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close = ui.button("Отмена").clicked();
                        if ui
                            .add_enabled(
                                !park.tools.busy(),
                                egui::Button::new("Сохранить и проверить"),
                            )
                            .clicked()
                        {
                            match park
                                .tools
                                .save_paths(adb.trim().into(), scrcpy.trim().into())
                            {
                                Ok(()) => {
                                    park.refresh(ctx);
                                    close = true;
                                }
                                Err(e) => self.path_error = Some(e),
                            }
                        }
                    });
                });
            self.paths &= !close;
        }
        if !self.paths || !allowed {
            self.draft = None;
            self.path_error = None;
        }
        let mut page = None;
        let mut close = false;
        if !self.open {
            self.inline_paths = None;
            self.inline_status = None;
        }
        egui::Window::new("Настройки DroidHub").open(&mut self.open).title_bar(false).frame(egui::Frame::window(&ctx.style()).fill(egui::Color32::from_gray(24)).inner_margin(16)).default_size([608.,488.]).min_size([508.,388.]).collapsible(false).show(ctx,|ui|{
            ui.label(egui::RichText::new("Настройки").font(super::chrome::bold(ui,23.)));
            ui.add_space(6.);
            egui::ScrollArea::vertical().max_height((ui.available_height()-44.).max(260.)).show(ui,|ui|{
                super::chrome::surface().show(ui,|ui|{
                    ui.set_width(ui.available_width());
                    ui.label(egui::RichText::new("Пути к утилитам (ADB и scrcpy)").font(super::chrome::bold(ui,16.)));
                    let (adb,scrcpy)=self.inline_paths.get_or_insert_with(||{
                        let display=|p:&Option<PathBuf>|p.as_ref().map(|p|p.display().to_string()).unwrap_or_default();
                        if allowed {(display(&park.tools.paths.adb),display(&park.tools.paths.scrcpy))}else{Default::default()}
                    });
                    for (label,input) in [("adb",&mut *adb),("scrcpy",&mut *scrcpy)]{
                        ui.weak(format!("Исполняемый файл {label}"));
                        ui.add_enabled(allowed,egui::TextEdit::singleline(input).margin(egui::Margin::symmetric(8,6)).desired_width(f32::INFINITY).hint_text("Автопоиск"));
                    }
                    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(),32.),egui::Layout::right_to_left(egui::Align::Center),|ui|{
                        if ui.add_enabled(allowed && !park.tools.busy(),egui::Button::new(egui::RichText::new("Сохранить и проверить").font(super::chrome::bold(ui,15.))).fill(egui::Color32::from_rgb(29,92,194))).clicked(){
                            self.inline_status=Some(match park.tools.save_paths(adb.trim().into(),scrcpy.trim().into()){
                                Ok(())=>{park.refresh(ctx);let state=|ok|if ok{"найден"}else{"не найден"};(false,format!("Сохранено · ADB {}, scrcpy {}",state(park.tools.paths.adb.is_some()),state(park.tools.paths.scrcpy.is_some())))},
                                Err(e)=>(true,e.into()),
                            });
                        }
                        if !allowed {ui.weak("Режим просмотра");}
                    });
                    if allowed {park.tools.inspector_panel(ui);}
                    if let Some((error,text))=&self.inline_status{ui.colored_label(if *error{egui::Color32::LIGHT_RED}else{egui::Color32::LIGHT_GREEN},text);}
                });
                ui.add_space(6.);
                super::chrome::surface().show(ui,|ui|{
                    ui.set_width(ui.available_width());
                    ui.label(egui::RichText::new("USB и локальные устройства").font(super::chrome::bold(ui,16.)));
                    ui.weak("Пошаговая диагностика USB-подключения и расширенный список устройств ADB.");
                    ui.horizontal_wrapped(|ui|{
                        ui.spacing_mut().interact_size.y=30.;if ui.button("Мастер подключения USB…").clicked(){
                            page=Some(0);park.wizard=Some(Default::default());
                        }
                        if ui.button("Список устройств USB…").clicked(){page=Some(7);}
                        if ui.button("Диагностика USB").clicked(){page=Some(6);}
                    });
                });
                super::chrome::surface().show(ui,|ui|{
                    ui.set_width(ui.available_width());
                    ui.label(egui::RichText::new("Удалённый сервер (Hub) и стенд").font(super::chrome::bold(ui,16.)));
                    ui.weak("Настройка подключения к серверу DroidHub, привязка USB-серийников к устройствам Hub и симуляция шлюза.");
                    ui.horizontal_wrapped(|ui|{
                        ui.spacing_mut().interact_size.y = 30.;
                        if ui.add_enabled(allowed, egui::Button::new("Подключение Hub…")).clicked(){page=Some(5);}
                        if ui.add_enabled(allowed, egui::Button::new("Привязки USB и Hub…")).clicked(){page=Some(8);}
                        if ui.button("Шлюз стенда…").clicked(){self.lab=Some(gateway_lab::Lab::new(2));close=true;}
                        if ui.add_enabled(allowed, egui::Button::new("Сеть")).clicked(){page=Some(2);}
                    });
                });
                if allowed{
                    ui.group(|ui|{
                        ui.set_width(ui.available_width());
                        ui.label(egui::RichText::new("Запуск и данные").font(super::chrome::bold(ui,16.)));
                        if droidhub_core::paths::desktop_import_dir()!=history::storage_dir(){
                            ui.collapsing("Перенос из Desktop 1.0.60",|ui|self.import.show(ui,park));
                        }
                        park.login.show(ui);
                        park.background.show(ui);
                        ui.collapsing("Резервная копия и восстановление",|ui|self.backup.show(ui));
                    });
                }
            });
            ui.separator();
            ui.horizontal(|ui|{
                if ui.button("Справка").clicked(){self.help=true;}
                if ui.button("Парк").clicked(){page=Some(0);}
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui|close |= ui.button("Закрыть").clicked());
            });
        });
        if let Some(id) = page {
            self.open = false;
            park.page = id;
        }
        self.open &= !close;
        let mut dismiss = false;
        egui::Window::new("Справка DroidHub")
            .open(&mut self.help)
            .default_size([730., 510.])
            .min_size([590., 390.])
            .collapsible(false)
            .show(ctx, |ui| {
                let mut changed = false;
                ui.horizontal_wrapped(|ui| {
                    ui.heading("Справка");
                    for (idx, (title, _)) in HELP.iter().enumerate() {
                        changed |= ui.selectable_value(&mut self.topic, idx, *title).changed();
                    }
                });
                ui.separator();
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let mut scroll = egui::ScrollArea::vertical()
                        .max_height((ui.available_height() - 52.).max(240.))
                        .auto_shrink([false, false]);
                    if changed {
                        scroll = scroll.vertical_scroll_offset(0.);
                    }
                    scroll.show(ui, |ui| {
                        let text = egui::RichText::new(HELP[self.topic].1);
                        ui.add(
                            egui::Label::new(if self.topic == 0 {
                                text.monospace()
                            } else {
                                text
                            })
                            .selectable(true)
                            .wrap(),
                        );
                    });
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    dismiss = ui.button("Закрыть").clicked()
                });
            });
        self.help &= !dismiss;
        if !self.help {
            self.topic = 0;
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
            ui.monospace(dir.display().to_string());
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
        ui.weak("Копия останется в Rust Lab. Исходные данные Python не меняются. Сетевая база содержит адреса и ключи подключений. Для проверки Хранилища может потребоваться Связка ключей.");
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
fn settings_preview_keeps_usb_visible_and_does_not_copy_paths() {
    let ctx = egui::Context::default();
    let mut park = Park::default();
    park.tools.paths.adb = Some(PathBuf::from("private-tool-location"));
    let mut dialogs = Dialogs {
        open: true,
        ..Default::default()
    };
    let draw = |dialogs: &mut Dialogs, park: &mut Park| {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1040., 620.),
                )),
                ..Default::default()
            },
            |ctx| dialogs.show(ctx, park, false),
        )
    };
    draw(&mut dialogs, &mut park);
    let output = draw(&mut dialogs, &mut park);
    assert_eq!(dialogs.inline_paths, Some((String::new(), String::new())));
    assert!(output.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.text()=="USB и локальные устройства" && t.pos.y <400.)));
    assert!(park.pending.is_none());
}

#[test]
fn gateway_opens_from_settings_without_leaving_dialog_behind() {
    let ctx = egui::Context::default();
    let mut park = Park::default();
    let mut dialogs = Dialogs {
        open: true,
        ..Default::default()
    };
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
            |ctx| dialogs.show(ctx, &mut park, false),
        )
    };
    draw(vec![]);
    draw(vec![]);
    let pos = draw(vec![])
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Шлюз стенда…" => {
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
    assert!(!dialogs.open);
    assert!(park.pending.is_none());
}
