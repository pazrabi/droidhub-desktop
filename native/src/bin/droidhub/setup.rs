use super::{chrome, Park};
use eframe::egui;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::Path,
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

const STATES: [(&str, &str, &str); 6] = [
    ("ready", "ready_count", "Телефон отвечает"),
    ("unauthorized", "unauthorized_count", "Нужен доступ"),
    ("offline", "offline_count", "Нет связи по USB"),
    ("ambiguous", "ambiguous_count", "Совпадают идентификаторы"),
    ("unverified", "unverified_count", "USB не подтверждён"),
    ("unavailable", "other_count", "Телефон недоступен"),
];

// Check identities against the entire inventory, even for one phone's report.
fn usb_rows(rows: &[Value]) -> impl Iterator<Item = (&Value, usize)> {
    let mut serials = BTreeMap::new();
    let mut transports = BTreeMap::new();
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
    rows.iter().filter_map(move |row| {
        let s = row["serial"].as_str().unwrap_or("");
        if s.contains(':') || s.to_ascii_lowercase().starts_with("emulator-") {
            return None;
        }
        let i = match row["status"].as_str() {
            _ if s.is_empty()
                || serials.get(s) != Some(&1)
                || transport(row).is_some_and(|id| transports[&id] > 1) =>
            {
                3
            }
            Some("ready")
                if transport(row).is_none() || row["usb"].as_str().is_none_or(str::is_empty) =>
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
        Some((row, i))
    })
}

fn report(rows: &[Value], error: bool, initialized: bool) -> Value {
    scoped_report(rows, error, initialized, None)
}
fn scoped_report(rows: &[Value], error: bool, initialized: bool, serial: Option<&str>) -> Value {
    let mut counts = [0usize; 6];
    if !error && initialized {
        for (row, i) in usb_rows(rows) {
            if serial.is_none_or(|target| row["serial"] == target) {
                counts[i] += 1;
            }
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
            .map(|i| STATES[i].0)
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
type Names = BTreeMap<String, String>;

fn phone_names(park: &Park, missing: &[Value]) -> Names {
    let mut names = Names::new();
    for row in park.rows.iter().chain(missing) {
        let Some(serial) = row["serial"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let alias = park
            .organizer
            .as_ref()
            .map(|org| org.alias(serial))
            .unwrap_or_default();
        let model = row["model"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| park.marks.model(serial));
        let name = if !alias.is_empty() {
            alias
        } else if !model.is_empty() {
            model.to_owned()
        } else {
            "Телефон".into()
        };
        names.insert(serial.to_owned(), name);
    }
    // Number identical models consistently, without putting serials in the report selector.
    let mut counts = BTreeMap::new();
    for name in names.values() {
        *counts.entry(name.clone()).or_insert(0) += 1;
    }
    let mut indices = BTreeMap::new();
    for name in names.values_mut() {
        if counts[name] > 1 {
            let index = indices.entry(name.clone()).or_insert(0);
            *index += 1;
            *name = format!("{name} №{index}");
        }
    }
    names
}

#[derive(Clone, PartialEq, Eq)]
enum Scope {
    All,
    Phone(String),
    Run,
}

struct Preview {
    versions: String,
    counts: Vec<String>,
    targets: Option<usize>,
    json: String,
}

impl Preview {
    fn prepare(scope: &Scope, park: &Park, allowed: bool) -> Option<Self> {
        let mut data = scoped_report(
            &park.rows,
            park.error.is_some(),
            park.updated.is_some(),
            match scope {
                Scope::Phone(s) => Some(s),
                _ => None,
            },
        );
        if *scope == Scope::Run {
            data["run"] = park.history.support_run()?;
        }
        let mut versions = vec![format!("DroidHub Desktop {}", env!("CARGO_PKG_VERSION"))];
        if allowed {
            for (name, version) in &park.tools.versions {
                data["versions"][*name] = json!(version);
                versions.push(format!("{name} {version}"));
            }
        }
        let setup = &data["setup"];
        let mut counts: Vec<_> = STATES
            .iter()
            .filter_map(|&(_, key, label)| {
                let n = setup[key].as_u64()?;
                (n > 0).then(|| format!("{label} · {n}"))
            })
            .collect();
        if counts.is_empty() {
            counts.push(guidance(setup["status"].as_str()?).0.into());
        }
        Some(Self {
            versions: versions.join(" · "),
            counts,
            targets: data["run"]["targets"].as_array().map(Vec::len),
            json: serde_json::to_string_pretty(&data).ok()?,
        })
    }
}

#[derive(Default)]
pub struct Setup {
    scope: Option<Scope>,
    preview: Option<Preview>,
    destination: String,
    notice: String,
}

impl Setup {
    fn open(&mut self, scope: Option<Scope>) {
        self.scope = scope;
        self.preview = None;
        self.notice.clear();
    }
    pub(super) fn overview(&mut self) {
        self.open(None);
    }
    pub(super) fn in_report(&self) -> bool {
        self.scope.is_some()
    }
    pub(super) fn select_device(&mut self, serial: String) {
        self.open(Some(Scope::Phone(serial)));
    }
    pub fn preview_run(&mut self) {
        self.open(Some(Scope::Run));
    }

    fn show_report(&mut self, ui: &mut egui::Ui, park: &Park, allowed: bool, names: &Names) {
        let mut scope = self.scope.clone().unwrap_or(Scope::All);
        let devices: BTreeMap<_, _> = usb_rows(&park.rows)
            .filter_map(|(row, _)| {
                let serial = row["serial"].as_str()?;
                Some((serial, names.get(serial)?))
            })
            .collect();
        let title = match &scope {
            Scope::Phone(s) => names
                .get(s)
                .map(String::as_str)
                .unwrap_or("Выбранный телефон"),
            _ => "Все телефоны по USB",
        };
        ui.horizontal_wrapped(|ui| {
            ui.label("Телефоны");
            egui::ComboBox::from_id_salt("diagnostics-device")
                .selected_text(title)
                .width(ui.available_width().clamp(150., 320.))
                .truncate()
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut scope, Scope::All, "Все телефоны по USB");
                    for (&s, name) in &devices {
                        ui.selectable_value(&mut scope, Scope::Phone(s.into()), name.as_str());
                    }
                });
        });
        if !matches!(scope, Scope::Phone(_))
            && (park.history.has_selection() || scope == Scope::Run)
        {
            let mut include = scope == Scope::Run;
            if ui
                .checkbox(
                    &mut include,
                    "Добавить результаты выбранного запуска из истории",
                )
                .changed()
            {
                scope = if include { Scope::Run } else { Scope::All };
            }
        }
        if self.scope.as_ref() != Some(&scope) {
            self.open(Some(scope.clone()));
        }
        if let Scope::Phone(s) = &scope {
            if !devices.contains_key(s.as_str()) {
                self.preview = None;
                self.notice.clear();
                ui.label("Телефон не найден. Подключите его по USB или выберите другой телефон.");
                return;
            }
        }
        if self.preview.is_none() {
            self.preview = Preview::prepare(&scope, park, allowed);
        }
        let Some(preview) = &self.preview else {
            ui.colored_label(chrome::colors().error, "Этот запуск нельзя включить в отчёт. Снимите отметку или выберите другой запуск в истории.");
            return;
        };
        ui.add_space(6.);
        chrome::surface().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 7.;
            ui.strong("Что попадёт в отчёт");
            ui.label(&preview.versions);
            for count in &preview.counts {
                ui.label(count);
            }
            if let Some(n) = preview.targets {
                ui.label(format!("Результаты запуска · {}", phones(n as u64)));
            }
            ui.weak("Без имён, серийных номеров и паролей. Отчёт останется на этом компьютере.");
            ui.collapsing("Содержимое файла diagnostics.json", |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("report-json")
                    .max_height(210.)
                    .show(ui, |ui| {
                        ui.monospace(&preview.json);
                    });
            });
        });
        ui.add_space(6.);
        if self.destination.is_empty() {
            self.destination = std::env::home_dir()
                .unwrap_or_default()
                .join("DroidHub-diagnostics.zip")
                .to_string_lossy()
                .into_owned();
        }
        ui.label("Куда сохранить ZIP");
        if ui
            .add(egui::TextEdit::singleline(&mut self.destination).desired_width(f32::INFINITY))
            .changed()
        {
            self.notice.clear();
        }
        let refresh = ui
            .horizontal_wrapped(|ui| {
                if ui.add(chrome::primary("Сохранить ZIP")).clicked() {
                    self.notice =
                        match export(Path::new(self.destination.trim()), preview.json.as_bytes()) {
                            Ok(()) => "Отчёт сохранён на этом компьютере.",
                            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                                "Файл уже существует. Выберите другое имя."
                            }
                            Err(_) => "Проверьте полный путь, расширение .zip и права на папку.",
                        }
                        .into();
                }
                ui.button("Обновить отчёт").clicked()
            })
            .inner;
        if refresh {
            self.preview = None;
            self.notice.clear();
        }
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
    }
}

fn connect_tips(ui: &mut egui::Ui) {
    ui.label("1. Подключите телефон кабелем с передачей данных. Если используете USB-хаб, проверьте его питание.");
    ui.label("2. Разблокируйте телефон и включите отладку по USB в настройках разработчика.");
    ui.label("3. В запросе на телефоне разрешите отладку для этого компьютера.");
    ui.collapsing("Где найти настройки разработчика", |ui| {
        ui.label("Откройте «О телефоне» и семь раз нажмите «Номер сборки». Затем вернитесь в настройки и найдите раздел «Для разработчиков».");
    });
}

fn phone_rows(ui: &mut egui::Ui, park: &Park, missing: &[Value], names: &Names) -> Option<String> {
    let mut rows: Vec<_> = usb_rows(&park.rows)
        .chain(missing.iter().map(|row| (row, 2)))
        .collect();
    rows.sort_by_key(|(_, i)| *i == 0);
    let mut request = None;
    chrome::surface().show(ui, |ui| {
        ui.set_width(ui.available_width());
        for (index, (row, i)) in rows.into_iter().enumerate() {
            let serial = row["serial"].as_str().unwrap_or_default();
            let name = names.get(serial).map(String::as_str).unwrap_or("Телефон");
            let tid = row["transport"].as_str().unwrap_or_default();
            let (status, _, title) = STATES[i];
            if index != 0 {
                ui.separator();
            }
            ui.push_id(("usb-check", serial, tid, index), |ui| {
                ui.horizontal_wrapped(|ui| {
                    chrome::phone_icon(ui);
                    ui.vertical(|ui| {
                        ui.set_max_width((ui.available_width() - 230.).max(105.));
                        ui.add(egui::Label::new(egui::RichText::new(name).strong()).truncate())
                            .on_hover_text(name);
                        if let Some(model) = row["model"]
                            .as_str()
                            .filter(|m| !m.is_empty() && *m != name)
                        {
                            ui.add(egui::Label::new(egui::RichText::new(model).weak()).truncate())
                                .on_hover_text(model);
                        }
                    });
                    chrome::status_pill(
                        ui,
                        title,
                        if i == 0 {
                            chrome::StatusKind::Good
                        } else {
                            chrome::StatusKind::Warning
                        },
                    );
                });
                if i != 0 {
                    ui.label(guidance(status).1);
                }
                ui.collapsing("Подробнее", |ui| {
                    if i == 0 {
                        ui.label("Связь по USB есть. Отладка разрешена.");
                        if let Some((level, stale)) = park.marks.charge_value(serial, tid, None) {
                            ui.label(format!(
                                "Заряд · {level}%{}",
                                if stale {
                                    " (данные устарели)"
                                } else {
                                    ""
                                }
                            ));
                        }
                    }
                    if !serial.is_empty() {
                        ui.weak(format!("Серийный номер · {serial}"));
                    }
                    if let Some(port) = row["usb"].as_str().filter(|s| !s.is_empty()) {
                        ui.weak(format!("Порт USB · {port}"));
                    }
                    if !serial.is_empty()
                        && row["missing"] != true
                        && ui.button("Отчёт для поддержки").clicked()
                    {
                        request = Some(serial.to_owned());
                    }
                });
            });
        }
    });
    request
}

impl Park {
    pub(super) fn diagnostics(&mut self, ui: &mut egui::Ui, allowed: bool) {
        let missing = self.marks.missing(&self.rows);
        let names = phone_names(self, &missing);
        egui::ScrollArea::vertical()
            .id_salt(("usb-diagnostics", self.setup.in_report()))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.;
                if self.setup.in_report() {
                    let mut setup = std::mem::take(&mut self.setup);
                    setup.show_report(ui, self, allowed, &names);
                    self.setup = setup;
                    return;
                }
                let state = wizard_state(
                    &self.rows,
                    self.error.is_some(),
                    self.updated.is_some(),
                    allowed && self.tools.paths.adb.is_none(),
                );
                let status = state["status"].as_str().unwrap_or_default();
                let empty = status == "empty" && missing.is_empty();
                if matches!(status, "adb_error" | "adb_missing" | "checking") || empty {
                    chrome::surface().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let (title, next) = guidance(status);
                        ui.strong(title);
                        if empty {
                            connect_tips(ui);
                        } else if status == "adb_missing" {
                            ui.label("Откройте «Дополнительно» и проверьте путь к ADB.");
                        } else if status == "adb_error" && allowed {
                            ui.label("Откройте «Дополнительно», запустите локальный ADB и повторите проверку.");
                        } else {
                            ui.label(next);
                        }
                        if let Some(error) = &self.error {
                            ui.collapsing("Подробности ошибки", |ui| {
                                ui.label(error);
                            });
                        }
                    });
                } else if let Some(s) = phone_rows(ui, self, &missing, &names) {
                    self.setup.select_device(s);
                }
                ui.horizontal_wrapped(|ui| {
                    let can_check = self.pending.is_none();
                    if ui
                        .add_enabled(can_check, chrome::primary_if(can_check, "Проверить снова"))
                        .clicked()
                    {
                        self.refresh(ui.ctx());
                    }
                    if ui.button("Отчёт для поддержки").clicked() {
                        self.setup.open(Some(Scope::All));
                    }
                    if self.pending.is_some() {
                        ui.spinner();
                    }
                });
                if !empty {
                    ui.collapsing("Телефона нет в списке", connect_tips);
                }
                if allowed {
                    self.health.show(ui, &self.selected, &names);
                }
                ui.separator();
                egui::CollapsingHeader::new("Дополнительно")
                    .default_open(matches!(status, "adb_error" | "adb_missing") && allowed)
                    .show(ui, |ui| {
                        if allowed {
                            self.tools.show(ui);
                            self.preflight.show(ui, &self.selected);
                        }
                        self.hotplug.show(ui, allowed);
                        if self.pilot_end.is_none() {
                            self.live.show(ui, &self.selected, allowed);
                        }
                        self.pilot.show(ui);
                    });
            });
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

fn wizard_state(rows: &[Value], failed: bool, initialized: bool, no_adb: bool) -> Value {
    let mut setup = report(rows, failed, initialized)["setup"].take();
    // A server already running can answer even without a local adb executable.
    if failed && no_adb {
        setup["status"] = json!("adb_missing");
    }
    setup
}

fn guidance(status: &str) -> (&'static str, &'static str) {
    match status {
        "adb_missing" => ("Не найдена программа ADB", "Проверьте путь к ADB в настройках подключения."),
        "checking" => ("Ищем телефоны…", "Оставьте телефон подключённым к компьютеру."),
        "adb_error" => ("Нет ответа от ADB", "Запустите локальный ADB в настройках подключения и повторите проверку."),
        "empty" => ("Телефоны не найдены", "Подключите телефон кабелем с передачей данных."),
        "unauthorized" => ("Разрешите отладку по USB", "Разблокируйте телефон и нажмите «Разрешить» в запросе на отладку по USB."),
        "offline" => ("Нет связи по USB", "Разблокируйте телефон и переподключите кабель. Если используете USB-хаб, проверьте его питание."),
        "ambiguous" => ("Совпадают идентификаторы", "Подключайте телефоны по одному и сверяйте серийные номера в подробностях."),
        "unverified" => ("USB не подтверждён", "Подключите телефон напрямую кабелем с передачей данных и повторите проверку."),
        "ready" => ("Телефоны готовы к работе", "Можно открыть экран телефона или выбрать скрипт."),
        "ready_with_issues" => ("Часть телефонов требует внимания", "Можно продолжить с готовыми телефонами."),
        _ => ("Телефон пока недоступен", "Дождитесь загрузки Android и повторите проверку."),
    }
}

impl Wizard {
    pub(super) fn show(&mut self, ctx: &egui::Context, park: &mut Park, allowed: bool) -> bool {
        self.checking &= park.pending.is_some();
        let mut close = false;
        let modal = chrome::modal("connect-usb").show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 64.).clamp(260., 600.));
            ui.horizontal(|ui| {
                if self.page != Page::Overview
                    && ui
                        .button("←")
                        .on_hover_text("К проверке подключения")
                        .clicked()
                {
                    self.page = Page::Overview;
                }
                let title = match self.page {
                    Page::Overview => "Подключение по USB",
                    Page::Paths => "Настройки подключения",
                    Page::Support => "Отчёт для поддержки",
                };
                ui.label(egui::RichText::new(title).font(chrome::bold(ui, 18.)));
                chrome::trailing(ui, |ui| {
                    close = ui
                        .add_sized([28., 28.], egui::Button::new("×").frame(false))
                        .on_hover_text("Закрыть · Esc")
                        .clicked();
                });
            });
            ui.separator();
            let height = (ctx.screen_rect().height() - 152.).clamp(130., 520.);
            if self.page != Page::Overview {
                egui::ScrollArea::vertical()
                    .id_salt(("usb-wizard", self.page == Page::Support))
                    .max_height(height)
                    .show(ui, |ui| {
                        if self.page == Page::Paths && allowed {
                            park.tools.panel(ui, true);
                        } else {
                            self.support
                                .show_report(ui, park, allowed, &phone_names(park, &[]));
                        }
                    });
                return;
            }
            let state = wizard_state(
                &park.rows,
                park.error.is_some() && !self.checking,
                park.updated.is_some() && !self.checking,
                allowed && park.tools.paths.adb.is_none(),
            );
            let status = state["status"].as_str().unwrap_or_default();
            let ready = state["ready_count"].as_u64().unwrap_or_default();
            egui::ScrollArea::vertical()
                .id_salt("wizard-check")
                .max_height(height)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 7.;
                    if park.demo {
                        ui.weak("Демонстрационные данные");
                    }
                    if matches!(status, "checking" | "empty" | "adb_error" | "adb_missing") {
                        let (title, next) = guidance(status);
                        ui.strong(title);
                        if status == "empty" {
                            connect_tips(ui);
                        } else {
                            ui.label(next);
                        }
                    } else {
                        if ready > 0 {
                            ui.strong(format!("Готовы к работе · {}", phones(ready)));
                        }
                        if let Some(serial) = phone_rows(ui, park, &[], &phone_names(park, &[])) {
                            self.support.select_device(serial);
                            self.page = Page::Support;
                        }
                    }
                    ui.horizontal_wrapped(|ui| {
                        if allowed && ui.button("Настройки подключения").clicked()
                        {
                            self.page = Page::Paths;
                        }
                        if ui.button("Отчёт для поддержки").clicked() {
                            self.support.open(Some(Scope::All));
                            self.page = Page::Support;
                        }
                    });
                });
            ui.separator();
            chrome::toolbar(ui, |ui| {
                let done = ready > 0 && !self.checking;
                if ui
                    .add_enabled(park.pending.is_none(), egui::Button::new("Проверить снова"))
                    .clicked()
                {
                    park.refresh(ctx);
                    self.checking = true;
                }
                chrome::trailing(ui, |ui| {
                    if ui
                        .add_enabled(done, chrome::primary_if(done, "Готово"))
                        .on_hover_text("Вернуться к телефонам · Enter")
                        .clicked()
                        || (done
                            && !ctx.wants_keyboard_input()
                            && ctx.input(|i| i.key_pressed(egui::Key::Enter)))
                    {
                        close = true;
                    }
                });
            });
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
