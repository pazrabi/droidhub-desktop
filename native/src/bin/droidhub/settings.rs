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
    pub help: bool,
    topic: usize,
    backup: Backup,
}
const HELP:[(&str,&str);6]=[
("Парк","Нажмите на модель телефона, чтобы узнать состояние USB, заряд и занятость. Двойной щелчок по модели готового телефона откроет вкладку экрана и заменит текущий выбор. Для групповых действий отметьте нужные телефоны флажками.\n\nПосле переподключения проверьте выбор заново. При конфликте серийных номеров подключайте телефоны по одному. Заряд в карточке обновляется по кнопке."),
("USB","Подключите телефон кабелем с передачей данных. Включите отладку по USB и подтвердите запрос на телефоне. В настройках проверьте путь к ADB и запустите локальный сервер.\n\nЕсли пропал весь парк, проверьте питание хаба и соединение с компьютером. В диагностике USB доступны мастер подключения, замер переподключения и отчёт для поддержки."),
("Экраны","Выберите устройство и откройте «Экран телефона». Для просмотра кадров достаточно ADB. Для H.264 нужен FFmpeg, для отдельного окна — scrcpy.\n\nВыберите от двух до двадцати телефонов для сетки. Групповые нажатия включайте только после сверки экранов. При обрыве связи проверьте результат на телефоне перед повтором."),
("Скрипты","Выберите готовые устройства, сценарий и параметры. Проверьте план и подтвердите запуск. В очереди можно посмотреть состояние задания и запросить отмену. Закрытие окна не останавливает запущенный фоновый процесс.\n\nВ истории выберите запуск, чтобы посмотреть этапы и подготовить отчёт. Для повтора одной цели выберите исходный телефон в Парке."),
("Hub и сеть","Подключитесь к Hub на одноимённой вкладке. Для привязки выберите один USB-телефон в Парке и сверьте устройство на сервере. Записи Hub без однозначной USB-привязки отображаются отдельно.\n\nВ разделе «Сеть» проверьте профиль и текущие настройки Android. При проверке внешнего IP сервис api.country.is видит адрес телефона."),
("Данные","Хранилище использует системную защиту macOS или Windows. Зашифрованный файл сохраняется в резервной копии. Для расшифровки нужен исходный системный ключ.\n\nКопия папки данных может содержать серийные номера, сетевые параметры и историю. Храните её в защищённом месте. Для отправки в поддержку используйте предварительный просмотр отчёта USB.")
];
impl Dialogs {
    pub(super) fn show(&mut self, ctx: &egui::Context, park: &mut Park, allowed: bool) {
        if ctx.input(|i| i.key_pressed(egui::Key::F1)) {
            self.help = true;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.help {
                self.help = false;
            } else {
                self.open = false;
            }
        }
        let mut page = None;
        egui::Window::new("Настройки DroidHub")
            .open(&mut self.open)
            .default_width(550.)
            .vscroll(true)
            .show(ctx, |ui| {
                if allowed {
                    ui.heading("Программы и запуск");
                    park.tools.show(ui);
                    park.login.show(ui);
                    park.background.show(ui);
                    ui.separator();
                } else {
                    ui.weak("В режиме просмотра доступны справка и диагностика.");
                }
                ui.horizontal_wrapped(|ui| {
                    for (id, title) in [
                        (0, "Парк"),
                        (6, "Диагностика USB"),
                        (5, "Hub и привязки"),
                        (2, "Сеть"),
                    ] {
                        if ui
                            .add_enabled(allowed || matches!(id, 0 | 6), egui::Button::new(title))
                            .clicked()
                        {
                            page = Some(id);
                        }
                    }
                    if ui.button("Справка").clicked() {
                        self.help = true;
                    }
                });
                if allowed {
                    ui.separator();
                    ui.collapsing(
                        "Резервная копия и восстановление",
                        |ui| self.backup.show(ui),
                    );
                }
            });
        if let Some(id) = page {
            self.open = false;
            park.page = id;
        }
        egui::Window::new("Справка DroidHub")
            .open(&mut self.help)
            .default_width(540.)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (idx, (title, _)) in HELP.iter().enumerate() {
                        ui.selectable_value(&mut self.topic, idx, *title);
                    }
                });
                ui.separator();
                ui.label(HELP[self.topic].1);
            });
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
