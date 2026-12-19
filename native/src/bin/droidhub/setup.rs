use eframe::egui;
use serde_json::{json, Value};
use std::{
    io::{self, Write},
    path::Path,
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

fn report(rows: &[Value], error: bool, initialized: bool) -> Value {
    scoped_report(rows, error, initialized, None)
}
fn scoped_report(rows: &[Value], error: bool, initialized: bool, serial: Option<&str>) -> Value {
    let mut counts = [0usize; 6];
    if !error && initialized {
        let mut serials = std::collections::BTreeMap::new();
        let mut transports = std::collections::BTreeMap::new();
        let transport = |row: &Value| {
            row["transport"]
                .as_str()?
                .parse::<u64>()
                .ok()
                .filter(|id| *id > 0)
        };
        for row in rows {
            if let Some(s) = row["serial"].as_str() {
                *serials.entry(s).or_insert(0usize) += 1;
            }
            if let Some(id) = transport(row) {
                *transports.entry(id).or_insert(0usize) += 1;
            }
        }
        for row in rows {
            let s = row["serial"].as_str().unwrap_or("");
            if serial.is_some_and(|target| target != s)
                || s.contains(':')
                || s.to_ascii_lowercase().starts_with("emulator-")
            {
                continue;
            }
            let i = match row["status"].as_str() {
                _ if s.is_empty()
                    || serials.get(s) != Some(&1)
                    || transport(row).is_some_and(|id| transports[&id] > 1) =>
                {
                    3
                }
                Some("ready")
                    if transport(row).is_none()
                        || row["usb"].as_str().is_none_or(str::is_empty) =>
                {
                    4
                }
                Some("ready") => 0,
                Some("unauthorized") => 1,
                Some("offline") => 2,
                Some("conflict") => 3,
                _ if row["state"] == "device" && row["usb"].as_str().is_none_or(str::is_empty) => 4,
                _ => 5,
            };
            counts[i] += 1;
        }
    }
    let [ready, unauthorized, offline, ambiguous, unverified, other] = counts;
    let status = if error {
        "adb_error"
    } else if !initialized {
        "checking"
    } else if ready > 0 && ready != counts.iter().sum::<usize>() {
        "ready_with_issues"
    } else {
        counts
            .iter()
            .position(|v| *v != 0)
            .map(|i| {
                [
                    "ready",
                    "unauthorized",
                    "offline",
                    "ambiguous",
                    "unverified",
                    "unavailable",
                ][i]
            })
            .unwrap_or("empty")
    };
    json!({"schema_version":1,"versions":{"desktop":env!("CARGO_PKG_VERSION")},"run":null,"setup":{"status":status,"ready_count":ready,"unauthorized_count":unauthorized,"offline_count":offline,"ambiguous_count":ambiguous,"unverified_count":unverified,"other_count":other}})
}
fn export(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("zip"))
    {
        return Err(io::Error::other("Укажите полный путь к ZIP"));
    }
    let mut out = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    let mut zip = ZipWriter::new(out.as_file_mut());
    zip.start_file(
        "diagnostics.json",
        SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
    )?;
    zip.write_all(bytes)?;
    zip.finish()?.sync_all()?;
    out.persist_noclobber(path)?;
    Ok(())
}
#[derive(Default)]
pub struct Setup {
    serial: Option<String>,
    from_history: bool,
    preview: String,
    destination: String,
    notice: String,
}
impl Setup {
    pub(super) fn select_device(&mut self, serial: String) {
        self.serial = Some(serial);
        self.from_history = false;
        self.preview.clear();
        self.notice.clear();
    }
    pub fn preview_run(&mut self) {
        self.serial = None;
        self.preview.clear();
        self.notice.clear();
        self.from_history = true;
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        rows: &[Value],
        failed: bool,
        initialized: bool,
        history: &super::history::History,
        tools: Option<&super::tools::Tools>,
    ) {
        let devices = rows
            .iter()
            .filter_map(|row| row["serial"].as_str())
            .filter(|s| {
                !s.is_empty()
                    && !s.contains(':')
                    && !s.to_ascii_lowercase().starts_with("emulator-")
            })
            .collect::<std::collections::BTreeSet<_>>();
        let before = self.serial.clone();
        egui::ComboBox::from_id_salt("diagnostics-device")
            .selected_text(self.serial.as_deref().unwrap_or("Все USB-устройства"))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.serial, None, "Все USB-устройства");
                for s in &devices {
                    ui.selectable_value(&mut self.serial, Some(s.to_string()), *s);
                }
            });
        if self.serial != before {
            self.preview.clear();
            self.notice.clear();
        }
        if self.serial.as_deref().is_some_and(|s| !devices.contains(s)) && !failed {
            ui.label("Выбранное устройство отсутствует. Подключите его или измените выбор.");
            return;
        }
        let mut data = match self.serial.as_deref() {
            Some(s) => scoped_report(rows, failed, initialized, Some(s)),
            None => report(rows, failed, initialized),
        };
        let setup = &data["setup"];
        let status = setup["status"].as_str().unwrap();
        ui.heading("Мастер подключения USB");
        ui.label(match status{
    "adb_error"=>"Нет ответа от ADB. Проверьте Platform Tools и запустите adb start-server.",
    "checking"=>"Ожидаем первый ответ ADB…",
    "empty"=>"Подключите телефон кабелем с передачей данных. В параметрах разработчика включите отладку по USB.",
    "ready"=>"Все подключённые телефоны готовы.",
    "ready_with_issues"=>"Часть телефонов готова. Для остальных проверьте рекомендации ниже.",
    _=>"Пока нет готовых USB-устройств."
});
        ui.label(format!("Готовы к работе · {}", setup["ready_count"]));
        for (key,label) in [
("unauthorized_count","Разблокируйте телефон и подтвердите отладку для этого компьютера."),
("offline_count","Нет связи. Проверьте питание хаба и переподключите кабель."),
("ambiguous_count","Конфликт идентификаторов. Подключайте телефоны по одному и сверяйте серийные номера."),
("unverified_count","USB не подтверждён. Проверьте кабель и способ подключения."),
("other_count","Неизвестный режим. Дождитесь загрузки Android и обновите список.")]{
if setup[key]!=0{ui.label(format!("{} · {label}",setup[key]));}
}
        ui.separator();
        ui.heading("Отчёт для поддержки");
        ui.label("Версия приложения и количество устройств по состояниям. Для добавления результатов выберите все USB-устройства и запуск в истории скриптов.");
        let basic = ui.button("Подготовить отчёт").clicked();
        let detailed = ui
            .add_enabled(
                self.serial.is_none() && history.has_selection(),
                egui::Button::new("Подготовить с результатами выбранного запуска"),
            )
            .clicked();
        let detailed = std::mem::take(&mut self.from_history) || detailed;
        if detailed {
            let Some(run) = history.support_run() else {
                self.preview.clear();
                ui.label("Этот запуск нельзя включить в отчёт.");
                return;
            };
            data["run"] = run;
        }
        if basic || detailed {
            if let Some(tools) = tools {
                for (name, version) in &tools.versions {
                    data["versions"][*name] = json!(version);
                }
            }
            self.preview = serde_json::to_string_pretty(&data).unwrap();
            self.notice.clear();
            if self.destination.is_empty() {
                self.destination = std::env::home_dir()
                    .unwrap_or_default()
                    .join("DroidHub-diagnostics.zip")
                    .to_string_lossy()
                    .into_owned();
            }
        }
        if !self.preview.is_empty() {
            egui::ScrollArea::vertical()
                .id_salt("report")
                .max_height(240.)
                .show(ui, |ui| {
                    ui.monospace(&self.preview);
                });
            ui.add(egui::TextEdit::singleline(&mut self.destination).desired_width(500.));
            if ui.button("Сохранить ZIP").clicked() {
                self.notice =
                    match export(Path::new(self.destination.trim()), self.preview.as_bytes()) {
                        Ok(()) => "Отчёт сохранён",
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                            "Файл уже существует. Выберите другое имя."
                        }
                        Err(_) => "Проверьте полный путь, расширение .zip и права на папку.",
                    }
                    .into();
            }
            ui.label(&self.notice);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classification_and_privacy() {
        let rows = vec![
            json!({"serial":"private","status":"ready","model":"secret","usb":"1","transport":"7"}),
            json!({"serial":"b","status":"unauthorized"}),
            json!({"serial":"emulator-1","status":"offline"}),
            json!({"serial":"host:123","status":"ready"}),
        ];
        let value = report(&rows, false, true);
        assert_eq!(value["setup"]["status"], "ready_with_issues");
        assert_eq!(value["setup"]["ready_count"], 1);
        assert_eq!(value["setup"]["offline_count"], 0);
        assert!(!value.to_string().contains("private") && !value.to_string().contains("secret"));
        assert_eq!(report(&rows, true, true)["setup"]["ready_count"], 0);
        assert_eq!(report(&[], false, true)["setup"]["status"], "empty");
    }
    #[test]
    fn zip_contains_only_preview_and_never_overwrites() {
        use std::io::Read;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("report.zip");
        let data = report(&[], false, true).to_string();
        export(&path, data.as_bytes()).unwrap();
        assert!(export(&path, b"other").is_err());
        let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
        assert_eq!(archive.len(), 1);
        let mut text = String::new();
        archive
            .by_name("diagnostics.json")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, data);
    }
}

#[test]
fn scoped_report_counts_all_conflicting_rows_without_names() {
    let rows = [
        json!({"serial":"secret","status":"conflict"}),
        json!({"serial":"secret","status":"conflict"}),
        json!({"serial":"other","status":"ready"}),
    ];
    let out = scoped_report(&rows, false, true, Some("secret"));
    assert_eq!(out["setup"]["ambiguous_count"], 2);
    assert_eq!(out["setup"]["ready_count"], 0);
    assert!(!out.to_string().contains("secret"));
}

#[derive(Default, PartialEq, Eq)]
enum Page {
    #[default]
    Overview,
    Paths,
    Support,
}
#[derive(Default)]
pub(super) struct Wizard {
    page: Page,
    checking: bool,
    support: Setup,
}

fn phones(n: u64) -> String {
    let word = match (n % 100, n % 10) {
        (11..=19, _) => "телефонов",
        (_, 1) => "телефон",
        (_, 2..=4) => "телефона",
        _ => "телефонов",
    };
    format!("{n} {word}")
}

fn guidance(status: &str) -> (&'static str, &'static str, &'static str) {
    match status{
        "adb_missing"=>("ADB НЕ НАЙДЕН","Утилита ADB не найдена в системе","Откройте настройки ADB и укажите путь к adb из Android Platform Tools. Затем запустите локальный ADB."),
        "checking"=>("ОПРОС…","Поиск и опрос подключений через ADB…","Дождитесь окончания проверки USB-портов."),
        "adb_error"=>("СБОЙ ADB","Ошибка при обращении к ADB-серверу","Проверьте настройки ADB, запустите локальный сервер и нажмите «Проверить снова»."),
        "empty"=>("НЕТ ТЕЛЕФОНОВ","ADB не обнаружил ни одного подключённого телефона","1. Используйте USB-кабель с передачей данных.\n2. Разблокируйте телефон и включите отладку по USB в параметрах разработчика.\n3. Проверьте питание хаба и нажмите «Проверить снова»."),
        "unauthorized"=>("ЖДЁТ ДОВЕРИЯ","Телефон ожидает разрешения на отладку","Разблокируйте телефон и подтвердите запрос отладки по USB для этого компьютера."),
        "offline"=>("НЕТ СВЯЗИ","ADB видит телефон, но связь потеряна","Проверьте кабель и питание хаба, переподключите телефон и нажмите «Проверить снова»."),
        "ambiguous"=>("КОНФЛИКТ ID","Обнаружены повторяющиеся или некорректные идентификаторы","Подключайте телефоны по одному и сверяйте серийные номера."),
        "unverified"=>("ВЕРИФИКАЦИЯ","USB-подключение не подтверждено","Используйте кабель с передачей данных и нажмите «Проверить снова»."),
        "ready"=>("ГОТОВО","Все подключённые телефоны готовы к работе","Нажмите «Готово» или Enter, чтобы вернуться в «Парк»."),
        "ready_with_issues"=>("ЧАСТИЧНО","Часть телефонов готова к работе","Можно продолжить с готовыми телефонами. Для остальных проверьте состояние подключения ниже."),
        _=>("НЕДОСТУПЕН","Телефон сейчас недоступен для проверки","Дождитесь обычной загрузки Android и нажмите «Проверить снова»."),
    }
}

fn wizard_state(rows: &[Value], failed: bool, initialized: bool, no_adb: bool) -> Value {
    let mut setup = report(rows, failed, initialized)["setup"].take();
    // A server already running can answer even without a local adb executable.
    if failed && no_adb {
        setup["status"] = json!("adb_missing");
    }
    setup
}

impl Wizard {
    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        park: &mut super::Park,
        allowed: bool,
    ) -> bool {
        self.checking &= park.pending.is_some();
        let initialized = park.updated.is_some() && !self.checking;
        let failed = park.error.is_some() && !self.checking;
        let mut close = false;
        let modal = crate::chrome::modal("connect-usb").show(ctx, |ui| {
            ui.set_width(600.);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Подключение телефонов по USB")
                        .font(crate::chrome::bold(ui, 18.)),
                );
                crate::chrome::trailing(ui, |ui| {
                    close = ui
                        .add_sized([28., 28.], egui::Button::new("×").frame(false))
                        .on_hover_text("Закрыть · Esc")
                        .clicked();
                });
            });
            ui.separator();
            if self.page != Page::Overview {
                if ui.button("К проверке подключения").clicked() {
                    self.page = Page::Overview;
                    return;
                }
                egui::ScrollArea::vertical()
                    .max_height(350.)
                    .show(ui, |ui| {
                        if self.page == Page::Paths && allowed {
                            park.tools.panel(ui, true);
                        } else {
                            self.support.show(
                                ui,
                                &park.rows,
                                failed,
                                initialized,
                                &park.history,
                                allowed.then_some(&park.tools),
                            );
                        }
                    });
                return;
            }
            let state = wizard_state(
                &park.rows,
                failed,
                initialized,
                allowed && park.tools.paths.adb.is_none(),
            );
            let status = state["status"].as_str().unwrap_or_default();
            let ready = state["ready_count"].as_u64().unwrap_or_default();
            let (badge, title, next) = guidance(status);
            let kind = match status {
                "ready" => crate::chrome::StatusKind::Good,
                "adb_error" | "adb_missing" => crate::chrome::StatusKind::Error,
                "checking" => crate::chrome::StatusKind::Running,
                _ => crate::chrome::StatusKind::Warning,
            };
            crate::chrome::surface()
                .fill(crate::chrome::colors().canvas)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 6.;
                    crate::chrome::status_pill(ui, badge, kind);
                    ui.label(egui::RichText::new(title).font(crate::chrome::bold(ui, 17.)));
                    if park.demo {
                        ui.weak("Демонстрационные данные");
                    }
                    if ready > 0 {
                        ui.label(format!("Готово к работе: {}", phones(ready)));
                    }
                });
            ui.add_space(6.);
            ui.strong("Следующее действие");
            ui.label(next);
            for (key, reason) in [
                ("unauthorized_count", "Подтвердите отладку USB на телефоне"),
                ("offline_count", "Нет связи по USB"),
                ("ambiguous_count", "Конфликт идентификаторов"),
                ("unverified_count", "Подключение не подтверждено"),
                ("other_count", "Неизвестный режим устройства"),
            ] {
                if let Some(n) = state[key].as_u64().filter(|n| *n > 0) {
                    ui.label(format!("{reason} · {n}"));
                }
            }
            ui.separator();
            super::chrome::toolbar(ui, |ui| {
                if ui
                    .add_enabled(allowed, egui::Button::new("Настройки ADB…"))
                    .clicked()
                {
                    self.page = Page::Paths;
                }
                if ui.button("Диагностика…").clicked() {
                    self.page = Page::Support;
                }
                super::chrome::trailing(ui, |ui| {
                    let done = ready > 0 && !self.checking;
                    if ui
                        .add_enabled(done, super::chrome::primary_if(done, "Готово"))
                        .clicked()
                        || (done
                            && !ctx.wants_keyboard_input()
                            && ctx.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        close = true;
                    }
                    if ui
                        .add_enabled(park.pending.is_none(), egui::Button::new("Проверить снова"))
                        .clicked()
                    {
                        park.refresh(ctx);
                        self.checking = true;
                    }
                });
            });
            ui.weak("Enter — применить готовое подключение  |  Esc — закрыть");
        });
        !close && !modal.should_close()
    }
}

#[test]
fn wizard_only_counts_fresh_unambiguous_usb_phones() {
    let ready = json!({"serial":"A","state":"device","usb":"1","status":"ready","transport":"7"});
    let rows = std::slice::from_ref(&ready);
    for (failed, initialized, no_adb, expected) in [
        (false, false, false, "checking"),
        (true, true, false, "adb_error"),
        (true, true, true, "adb_missing"),
        (false, true, true, "ready"),
    ] {
        let state = wizard_state(rows, failed, initialized, no_adb);
        assert_eq!(state["status"], expected);
        assert_eq!(state["ready_count"], u64::from(expected == "ready"));
    }
    let repeated = wizard_state(&[ready.clone(), ready.clone()], false, true, false);
    assert_eq!(repeated["status"], "ambiguous");
    assert_eq!(repeated["ready_count"], 0);
    let mut second = ready.clone();
    second["serial"] = json!("B");
    let collision = wizard_state(&[ready.clone(), second], false, true, false);
    assert_eq!(collision["ambiguous_count"], 2);
    for field in ["usb", "transport"] {
        let mut incomplete = ready.clone();
        incomplete[field] = Value::Null;
        assert_eq!(
            wizard_state(&[incomplete], false, true, false)["status"],
            "unverified"
        );
    }
    let unauthorized = json!({"serial":"B","status":"unauthorized"});
    let state = wizard_state(&[ready, unauthorized], false, true, false);
    assert_eq!(state["status"], "ready_with_issues");
    assert_eq!(state["ready_count"], 1);
    assert_eq!(state["unauthorized_count"], 1);
}
#[test]
fn wizard_covers_every_status_and_phone_count() {
    let statuses = [
        "adb_missing",
        "checking",
        "adb_error",
        "empty",
        "unauthorized",
        "offline",
        "ambiguous",
        "unverified",
        "unavailable",
        "ready",
        "ready_with_issues",
    ];
    let labels: std::collections::BTreeSet<_> = statuses.iter().map(|s| guidance(s).0).collect();
    assert_eq!(labels.len(), statuses.len());
    for (n, title) in [
        (0, "0 телефонов"),
        (1, "1 телефон"),
        (2, "2 телефона"),
        (11, "11 телефонов"),
        (14, "14 телефонов"),
        (21, "21 телефон"),
        (22, "22 телефона"),
    ] {
        assert_eq!(phones(n), title);
    }
}
