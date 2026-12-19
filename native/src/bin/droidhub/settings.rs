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

Отметьте телефоны флажками. Щелчок по карточке открывает сведения справа. Двойной щелчок по готовому телефону открывает экран. Флажки меняют групповой выбор. R открывает поле имени, D — подготовку отчёта, C — параметры проверки, S — экран.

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
            let modal = crate::chrome::modal("utility-paths").show(ctx, |ui| {
                ui.set_width(540.);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Настройка путей к утилитам")
                            .font(super::chrome::bold(ui, 17.5)),
                    );
                    super::chrome::trailing(ui, |ui| {
                        close = ui
                            .add_sized([28., 28.], egui::Button::new("×").frame(false))
                            .on_hover_text("Закрыть · Esc")
                            .clicked();
                    });
                });
                ui.add_space(8.);
                for (name, input) in [("adb", &mut *adb), ("scrcpy", &mut *scrcpy)] {
                    ui.weak(format!("Путь к исполняемому файлу {name}"));
                    ui.add(
                        egui::TextEdit::singleline(input)
                            .margin(egui::Margin::symmetric(8, 6))
                            .desired_width(f32::INFINITY)
                            .hint_text("Автопоиск"),
                    );
                    ui.add_space(6.);
                }
                if let Some(msg) = self.path_error {
                    ui.colored_label(crate::chrome::colors().error, msg);
                }
                if park.tools.busy() {
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
                ui.add_space(6.);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            !park.tools.busy(),
                            crate::chrome::primary_if(!park.tools.busy(), "Сохранить и проверить"),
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
                    close |= ui.button("Отмена").clicked();
                });
            });
            if modal.should_close() {
                close = true;
            }
            self.paths &= !close;
        }
        if !self.paths || !allowed {
            self.draft = None;
            self.path_error = None;
        }
        let mut page = None;
        let mut close = false;
        let mut open_lab = false;
        if !self.open {
            self.inline_paths = None;
            self.inline_status = None;
        }
        if self.open {
            let modal_w = (ctx.screen_rect().width() - 48.).clamp(480., 660.);
            let scroll_h = (ctx.screen_rect().height() - 180.).clamp(230., 560.);
            let scrim = if crate::chrome::colors().canvas.r() < 128 {
                egui::Color32::from_black_alpha(155)
            } else {
                egui::Color32::from_black_alpha(75)
            };
            egui::Area::new(egui::Id::new("settings-scrim"))
                .order(egui::Order::Middle)
                .fixed_pos(ctx.screen_rect().min)
                .interactable(true)
                .show(ctx, |ui| {
                    let rect = ctx.screen_rect();
                    ui.painter().rect_filled(rect, 0., scrim);
                    if ui.allocate_rect(rect, egui::Sense::click()).clicked() {
                        close = true;
                    }
                });
            egui::Window::new("Настройки DroidHub")
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0., 0.))
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .fixed_size([
                    modal_w,
                    (scroll_h + 110.).min(ctx.screen_rect().height() - 40.),
                ])
                .frame(
                    egui::Frame::window(&ctx.style())
                        .fill(crate::chrome::colors().canvas)
                        .inner_margin(18),
                )
                .show(ctx, |ui| {
                    ui.set_width(modal_w);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Настройки").font(super::chrome::bold(ui, 19.)),
                        );
                        super::chrome::trailing(ui, |ui| {
                            if ui
                                .add_sized([28., 28.], egui::Button::new("×").frame(false))
                                .on_hover_text("Закрыть · Esc")
                                .clicked()
                            {
                                close = true;
                            }
                            ui.add_space(6.);
                            super::chrome::appearance(ui);
                        });
                    });
                    if ui
                        .data(|d| d.get_temp::<bool>(egui::Id::new("appearance-write-error")))
                        .unwrap_or_default()
                    {
                        ui.colored_label(
                            crate::chrome::colors().error,
                            "Не удалось сохранить тему для следующего запуска.",
                        );
                    }
                    ui.add_space(8.);
                    egui::ScrollArea::vertical()
                        .max_height(scroll_h)
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                        )
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 10.;
                            let action_row =
                                |ui: &mut egui::Ui,
                                 title: &str,
                                 subtitle: &str,
                                 btn_label: &str,
                                 enabled: bool| {
                                    let mut clicked = false;
                                    ui.horizontal(|ui| {
                                        super::chrome::trailing(ui, |ui| {
                                            clicked = ui
                                                .add_enabled(
                                                    enabled,
                                                    egui::Button::new(btn_label)
                                                        .min_size(egui::vec2(148., 28.)),
                                                )
                                                .clicked();
                                            ui.with_layout(
                                                egui::Layout::top_down(egui::Align::Min),
                                                |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.label(
                                                        egui::RichText::new(title)
                                                            .font(super::chrome::bold(ui, 13.5)),
                                                    );
                                                    ui.label(
                                                        egui::RichText::new(subtitle)
                                                            .size(12.)
                                                            .color(crate::chrome::colors().muted),
                                                    );
                                                },
                                            );
                                        });
                                    });
                                    clicked
                                };

                            super::chrome::surface().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 8.;
                                ui.label(
                                    egui::RichText::new("USB и локальные устройства")
                                        .font(super::chrome::bold(ui, 14.5)),
                                );
                                if action_row(
                                    ui,
                                    "Мастер подключения USB",
                                    "Пошаговая проверка кабеля, отладки и доступа ADB",
                                    "Открыть мастер",
                                    true,
                                ) {
                                    page = Some(0);
                                    park.wizard = Some(Default::default());
                                }
                                ui.separator();
                                if action_row(
                                    ui,
                                    "Список устройств ADB",
                                    "Расширенная таблица USB-подключений и окон scrcpy",
                                    "Список USB",
                                    true,
                                ) {
                                    page = Some(7);
                                }
                                ui.separator();
                                if action_row(
                                    ui,
                                    "Диагностика и отчёты",
                                    "Проверка окружения, журнал и выгрузка отчёта USB",
                                    "Диагностика",
                                    true,
                                ) {
                                    page = Some(6);
                                }
                            });

                            super::chrome::surface().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 8.;
                                ui.label(
                                    egui::RichText::new("Удалённый сервер (Hub) и стенд")
                                        .font(super::chrome::bold(ui, 14.5)),
                                );
                                if action_row(
                                    ui,
                                    "Сервер DroidHub (Hub)",
                                    "Подключение и синхронизация удалённого парка",
                                    "Подключение Hub",
                                    allowed,
                                ) {
                                    page = Some(5);
                                }
                                ui.separator();
                                if action_row(
                                    ui,
                                    "Привязки USB и Hub",
                                    "Сопоставление локальных серийников и устройств Hub",
                                    "Привязки",
                                    allowed,
                                ) {
                                    page = Some(8);
                                }
                                ui.separator();
                                if action_row(
                                    ui,
                                    "Сеть и прокси",
                                    "Проверка внешнего IP и каскадных маршрутов",
                                    "Открыть сеть",
                                    allowed,
                                ) {
                                    page = Some(2);
                                }
                                ui.separator();
                                if action_row(
                                    ui,
                                    "Шлюз стенда",
                                    "Локальная симуляция шлюза и маршрутизации",
                                    "Шлюз стенда…",
                                    true,
                                ) {
                                    open_lab = true;
                                    close = true;
                                }
                            });

                            super::chrome::surface().show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 6.;
                                ui.label(
                                    egui::RichText::new("Пути к утилитам (ADB и scrcpy)")
                                        .font(super::chrome::bold(ui, 14.5)),
                                );
                                let (adb, scrcpy) = self.inline_paths.get_or_insert_with(|| {
                                    let display = |p: &Option<PathBuf>| {
                                        p.as_ref()
                                            .map(|p| p.display().to_string())
                                            .unwrap_or_default()
                                    };
                                    if allowed {
                                        (
                                            display(&park.tools.paths.adb),
                                            display(&park.tools.paths.scrcpy),
                                        )
                                    } else {
                                        Default::default()
                                    }
                                });
                                for (label, input) in [("adb", &mut *adb), ("scrcpy", &mut *scrcpy)]
                                {
                                    ui.weak(format!("Исполняемый файл {label}"));
                                    ui.add_enabled(
                                        allowed,
                                        egui::TextEdit::singleline(input)
                                            .margin(egui::Margin::symmetric(8, 6))
                                            .desired_width(f32::INFINITY)
                                            .hint_text("Автопоиск"),
                                    );
                                }
                                ui.add_space(2.);
                                let can_save = allowed && !park.tools.busy();
                                ui.horizontal(|ui| {
                                    if !allowed {
                                        ui.weak("Режим просмотра · редактирование отключено");
                                    }
                                    super::chrome::trailing(ui, |ui| {
                                        if ui
                                            .add_enabled(
                                                can_save,
                                                crate::chrome::primary_if(
                                                    can_save,
                                                    "Сохранить и проверить",
                                                )
                                                .min_size(egui::vec2(0., 30.)),
                                            )
                                            .clicked()
                                        {
                                            self.inline_status = Some(
                                                match park.tools.save_paths(
                                                    adb.trim().into(),
                                                    scrcpy.trim().into(),
                                                ) {
                                                    Ok(()) => {
                                                        park.refresh(ctx);
                                                        let state = |ok| {
                                                            if ok {
                                                                "найден"
                                                            } else {
                                                                "не найден"
                                                            }
                                                        };
                                                        (
                                                            false,
                                                            format!(
                                                                "Сохранено · ADB {}, scrcpy {}",
                                                                state(
                                                                    park.tools.paths.adb.is_some()
                                                                ),
                                                                state(
                                                                    park.tools
                                                                        .paths
                                                                        .scrcpy
                                                                        .is_some()
                                                                )
                                                            ),
                                                        )
                                                    }
                                                    Err(e) => (true, e.into()),
                                                },
                                            );
                                        }
                                    });
                                });
                                if allowed {
                                    park.tools.inspector_panel(ui);
                                }
                                if let Some((error, text)) = &self.inline_status {
                                    ui.colored_label(
                                        if *error {
                                            crate::chrome::colors().error
                                        } else {
                                            crate::chrome::colors().good
                                        },
                                        text,
                                    );
                                }
                            });

                            if allowed {
                                super::chrome::surface().show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.spacing_mut().item_spacing.y = 6.;
                                    ui.label(
                                        egui::RichText::new("Запуск и данные")
                                            .font(super::chrome::bold(ui, 14.5)),
                                    );
                                    if droidhub_core::paths::desktop_import_dir()
                                        != history::storage_dir()
                                    {
                                        ui.collapsing("Перенос из Desktop 1.0.60", |ui| {
                                            self.import.show(ui, park)
                                        });
                                    }
                                    park.login.show(ui);
                                    park.background.show(ui);
                                    ui.collapsing(
                                        "Резервная копия и восстановление",
                                        |ui| self.backup.show(ui),
                                    );
                                });
                            }
                        });
                    ui.add_space(6.);
                    ui.separator();
                    ui.add_space(4.);
                    super::chrome::toolbar(ui, |ui| {
                        if ui.button("Справка").clicked() {
                            self.help = true;
                        }
                        super::chrome::trailing(ui, |ui| {
                            close |= ui.add(super::chrome::primary("Закрыть")).clicked();
                        });
                    });
                });
        }
        if let Some(id) = page {
            self.open = false;
            park.page = id;
        }
        if open_lab {
            self.open_lab();
        }
        self.open &= !close;
        let mut dismiss = false;
        if self.help {
            let help_w = (ctx.screen_rect().width() - 64.).clamp(520., 720.);
            let help_h = (ctx.screen_rect().height() - 160.).clamp(240., 460.);
            let modal = crate::chrome::modal("help-dialog").show(ctx, |ui| {
                ui.set_width(help_w);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Справка").font(super::chrome::bold(ui, 19.)));
                    super::chrome::trailing(ui, |ui| {
                        dismiss |= ui
                            .add_sized([28., 28.], egui::Button::new("×").frame(false))
                            .on_hover_text("Закрыть · Esc")
                            .clicked();
                    });
                });
                ui.add_space(6.);
                let changed = super::chrome::segmented(
                    ui,
                    &mut self.topic,
                    &[
                        (0, HELP[0].0, None),
                        (1, HELP[1].0, None),
                        (2, HELP[2].0, None),
                    ],
                );
                ui.add_space(8.);
                super::chrome::surface()
                    .fill(crate::chrome::colors().canvas)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let mut scroll = egui::ScrollArea::vertical()
                            .max_height(help_h)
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
                ui.add_space(8.);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    dismiss |= ui.button("Закрыть").clicked()
                });
            });
            if modal.should_close() {
                dismiss = true;
            }
        }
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
