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
        for row in rows {
            let s = row["serial"].as_str().unwrap_or("");
            if serial.is_some_and(|target| target != s)
                || s.contains(':')
                || s.to_ascii_lowercase().starts_with("emulator-")
            {
                continue;
            }
            let i = match row["status"].as_str() {
                _ if s.is_empty() => 3,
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
            json!({"serial":"private","status":"ready","model":"secret"}),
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
