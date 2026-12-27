use eframe::egui;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::mpsc, thread};

fn choice_name(field: &str, value: &str) -> &'static str {
    match value {
        "" if field == "required_country" => "Не проверять",
        "ANY_FOREIGN" => "Любая, кроме России",
        "US" => "США",
        "BG" => "Болгария",
        "DE" => "Германия",
        "NL" => "Нидерланды",
        "GB" => "Великобритания",
        "FR" => "Франция",
        "IT" => "Италия",
        "ES" => "Испания",
        "PL" => "Польша",
        "TR" => "Турция",
        "KZ" => "Казахстан",
        "FI" => "Финляндия",
        "SE" => "Швеция",
        "CA" => "Канада",
        "JP" => "Япония",
        "SG" => "Сингапур",
        "AU" => "Австралия",
        "android_settings" => "В настройках телефона",
        "browser" if field == "auth_route" => "В браузере",
        "browser" => "Браузер",
        "youtube" => "YouTube",
        "telegram" => "Telegram",
        "vk" => "ВКонтакте",
        "tiktok" => "TikTok",
        "instagram" => "Instagram",
        _ => "Выберите…",
    }
}

fn days_label(days: i64) -> String {
    let noun = match (days % 100, days % 10) {
        (11..=14, _) => "дней",
        (_, 1) => "день",
        (_, 2..=4) => "дня",
        _ => "дней",
    };
    format!("{days} {noun}")
}

fn field_label(name: &str) -> &'static str {
    match name {
        "target_days" => "Длительность в днях",
        "region" => "Страна",
        "auth_route" => "Способ входа в Google",
        "platform" => "Где запустить",
        "duration_cycles" => "Число повторов",
        "required_country" => "Страна подключения",
        "min_battery" => "Минимальный заряд, %",
        "check_frame" => "Проверить, виден ли экран телефона",
        "check_control" => "Проверить управление телефоном",
        "check_network" => "Сверить страну с подключением к интернету",
        "strict_env" => "Проверять часовой пояс и язык телефона",
        "tg_notify" => "Отправлять уведомления в Telegram",
        "package" => "Код приложения в Android",
        _ => "Настройка",
    }
}

fn parameter(ui: &mut egui::Ui, name: &str, field: &Value, value: &mut Value) {
    let label = field_label(name);
    if let Some(mut checked) = value.as_bool() {
        if crate::chrome::labeled_checkbox(ui, ui.is_enabled(), &mut checked, label) {
            *value = json!(checked);
        }
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.weak(label);
        if let Some(options) = field["choices"].as_array() {
            egui::ComboBox::from_id_salt(name)
                .width(210.)
                .selected_text(choice_name(name, value.as_str().unwrap_or_default()))
                .show_ui(ui, |ui| {
                    for option in options {
                        ui.selectable_value(
                            value,
                            option.clone(),
                            choice_name(name, option.as_str().unwrap()),
                        );
                    }
                });
        } else if let Some(mut n) = value.as_i64() {
            let low = field["minimum"].as_i64().unwrap();
            let high = field["maximum"].as_i64().unwrap();
            if name == "target_days" {
                for preset in [7, 15, 30] {
                    ui.selectable_value(&mut n, preset, days_label(preset));
                }
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.;
                if ui.add_enabled(n > low, egui::Button::new("−")).clicked() {
                    n -= 1;
                }
                ui.add_sized([58., 26.], egui::DragValue::new(&mut n).range(low..=high))
                    .on_hover_text(format!("Введите число от {low} до {high}"));
                if ui.add_enabled(n < high, egui::Button::new("+")).clicked() {
                    n += 1;
                }
            });
            *value = json!(n);
        } else if let Value::String(v) = value {
            ui.add(
                egui::TextEdit::singleline(v)
                    .margin(egui::Margin::symmetric(8, 5))
                    .desired_width(230.),
            );
        }
    });
}

fn account_name(label: &str) -> String {
    let safe = label.trim();
    if safe.is_empty()
        || safe.contains('@')
        || safe
            .split(|c: char| !c.is_ascii_hexdigit())
            .any(|part| part.len() >= 32)
    {
        "Аккаунт из Хранилища".to_owned()
    } else {
        safe.to_owned()
    }
}

fn confirmation(
    title: &str,
    phones: &BTreeMap<String, String>,
    bindings: &Value,
    account: Option<&str>,
    params: &Value,
) -> String {
    let selected = bindings.as_object().unwrap();
    let names = selected
        .keys()
        .filter_map(|s| phones.get(s))
        .map(|name| format!("«{name}»"))
        .collect::<Vec<_>>();
    let target = match selected.len() {
        0 => "на выбранном телефоне".to_owned(),
        1 if names.len() == 1 => format!("на телефоне {}", names[0]),
        2..=4 if names.len() == selected.len() => format!("на телефонах {}", names.join(", ")),
        1 => "на одном телефоне".to_owned(),
        count => format!("на выбранных телефонах ({count})"),
    };
    let mut text = format!("Подтверждаю запуск «{title}» {target}");
    if let Some(label) = account {
        text.push_str(&format!(" · {label}"));
    }
    if let Some(days) = params["target_days"].as_i64() {
        text.push_str(&format!(" · {}", days_label(days)));
    }
    text
}

fn new_plan_available(req: &Value, path: &std::path::Path) -> Result<(), String> {
    if req["scenario"] != "google_warmup" || req["parent_run_id"].is_string() {
        return Ok(());
    }
    let id = req["params"]["account_entry_id"]
        .as_str()
        .unwrap_or_default();
    let plans = droidhub_core::google_warmup_store::PlanStore::new(
        path.with_file_name("google_warmup_plans.json"),
    );
    let unavailable = "Не удалось проверить планы. Откройте «Скрипты» и обновите список.";
    let in_use = "У этого аккаунта уже есть план. Откройте его в разделе «Скрипты» или выберите другой аккаунт.";
    if plans
        .unfinished()
        .map_err(|_| unavailable)?
        .iter()
        .any(|plan| plan.account_entry_id == id)
    {
        return Err(in_use.into());
    }
    // A queued first session can precede its entry in the plan store.
    if path.try_exists().map_err(|_| unavailable)? {
        let db =
            rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|_| unavailable)?;
        let pending: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM runs WHERE scenario='google_warmup'
             AND status IN ('queued','running') AND json_extract(params,'$.account_entry_id')=?1)",
                [id],
                |row| row.get(0),
            )
            .map_err(|_| unavailable)?;
        if pending {
            return Err(in_use.into());
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct Actions {
    pending: Option<mpsc::Receiver<Value>>,
    preparing: Option<Value>,
    checked_at: Option<std::time::Instant>,
    pub message: String,
    plan: Option<Value>,
    demo_confirmation: Option<Value>,
    retry: Option<Value>,

    pub(super) run: String,
    pub(super) report: Option<Box<super::history::History>>,
    workspace: bool,
    index: usize,
    params: Value,
    catalog: Vec<Value>,
    last_card: Option<super::catalog::Card>,
    account_picker: Option<super::warmup_plans_ui::VaultAccountPicker>,
    account_label: Option<(String, String)>,
    phone_names: BTreeMap<String, String>,
}

impl Actions {
    pub(super) fn open_report(&mut self, report: super::history::History) {
        self.invalidate_plan();
        self.account_picker = None;
        self.workspace = false;
        self.retry = None;
        self.message.clear();
        self.report = Some(Box::new(report));
    }
    pub(super) fn invalidate_plan(&mut self) {
        self.demo_confirmation = None;
        self.checked_at = None;
        if self.preparing.is_some() {
            self.pending = None;
            self.preparing = None;
        }
        if self.plan.take().is_some() {
            self.message = "Повторите проверку USB перед запуском.".into();
        }
    }
    pub(super) fn submit(&mut self, ui: &egui::Ui, req: Value) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        if req["op"] == "plan" {
            self.preparing = Some(req.clone());
            self.checked_at = Some(std::time::Instant::now());
        }
        self.message.clear();
        let ctx = ui.ctx().clone();
        thread::spawn(move || {
            let answer = new_plan_available(&req, &super::runner::path())
                .and_then(|()| super::runner::handle(&req).map_err(|e| e.to_string()));
            let _ = tx.send(answer.unwrap_or_else(|error| json!({"error":error})));
            ctx.request_repaint();
        });
    }
    pub fn poll(&mut self) {
        let Some(rx) = &self.pending else { return };
        let answer = match rx.try_recv() {
            Ok(v) => v,
            Err(mpsc::TryRecvError::Empty) => return,
            _ => {
                json!({"error":"Не удалось получить ответ. Проверьте состояние скрипта перед повтором."})
            }
        };
        self.pending = None;
        self.preparing = None;
        if let Some(error) = answer["error"].as_str() {
            self.message = error.into();
        } else if answer["instance"].is_string() {
            self.plan = Some(answer);
        } else if let Some(id) = answer["run_id"].as_str() {
            self.run = id.into();
            self.open_report(super::history::History::following(id));
            self.retry = None;
            self.message = "Скрипт добавлен в очередь".into();
        } else if let Some(status) = answer["status"].as_str() {
            self.message = status.into();
        } else if answer.get("cancel").is_some() {
            self.message = if answer["cancel"] == true {
                "Отмена запрошена"
            } else {
                "Нет активного запуска"
            }
            .into();
        }
    }
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
    }
    fn check_scope(&mut self, request: &Value, allowed: bool) {
        if !allowed
            || self.preparing.as_ref().is_some_and(|r| r != request)
            || self.plan.as_ref().is_some_and(|p| p["request"] != *request)
            || self.checked_at.is_some_and(|t| t.elapsed().as_secs() >= 60)
        {
            self.invalidate_plan();
        }
    }
    fn load_catalog(&mut self) {
        if self.catalog.is_empty() {
            self.catalog = serde_json::from_str::<Value>(include_str!("../../../scenarios.json"))
                .unwrap()["scenarios"]
                .as_array()
                .unwrap()
                .clone();
        }
    }
    pub(super) fn retry_target(&self) -> std::collections::BTreeMap<String, String> {
        self.retry
            .as_ref()
            .and_then(|req| {
                serde_json::from_value::<std::collections::BTreeMap<String, String>>(
                    req["bindings"].clone(),
                )
                .ok()
            })
            .filter(|targets| targets.len() == 1)
            .unwrap_or_default()
    }
    pub(super) fn prepare_retry(
        &mut self,
        req: Result<Value, String>,
        bindings: &Value,
    ) -> Result<(), String> {
        if self.pending.is_some() {
            return Err("Дождитесь завершения запроса".into());
        }
        // Even a failed journal lookup supersedes the previous confirmation.
        self.invalidate_plan();
        self.retry = None;
        let req = req?;
        if req["params"]["force_session"] == true {
            return Err("Создайте новый запуск с обычным расписанием.".into());
        }
        if req["bindings"] != *bindings {
            return Err("Отметьте тот же телефон в разделе «Телефоны». Если вы его переподключили, создайте новый запуск.".into());
        }
        super::runner::validate(&req)
            .map_err(|_| "Не удалось восстановить настройки скрипта".to_string())?;
        self.load_catalog();
        let index = self
            .catalog
            .iter()
            .position(|row| row["id"] == req["scenario"] && row["version"] == req["version"])
            .ok_or("Эта версия скрипта недоступна")?;
        self.report = None;
        self.workspace = true;
        self.index = index;
        self.params = req["params"].clone();
        self.account_picker = None;
        self.account_label = self.params["account_entry_id"].as_str().and_then(|id| {
            let picker = super::warmup_plans_ui::VaultAccountPicker::open_disk(
                &droidhub_core::paths::storage_dir().join("vault.dhv"),
            );
            picker
                .label_for(id)
                .map(|name| (id.to_owned(), account_name(&name)))
        });
        self.retry = Some(req);
        self.message = "Повтор подготовлен. Проверьте USB и подтвердите запуск.".into();
        Ok(())
    }
    pub(super) fn workspace_title(&self) -> Option<&str> {
        self.workspace
            .then(|| super::catalog::title(&self.catalog[self.index]))
    }
    pub(super) fn workspace_kind(&self) -> Option<super::catalog::ScenarioKind> {
        self.workspace
            .then(|| self.catalog.get(self.index))
            .flatten()
            .and_then(|row| row["id"].as_str())
            .map(super::catalog::ScenarioKind::for_scenario)
    }
    pub(super) fn description(&self) -> &str {
        super::catalog::description(&self.catalog[self.index])
    }
    pub(super) fn single_phone(&self) -> bool {
        self.workspace && self.catalog[self.index]["max_targets"] == 1
    }
    pub(super) fn set_phone_names(&mut self, names: BTreeMap<String, String>) {
        if self.phone_names != names {
            self.invalidate_plan();
            self.phone_names = names;
        }
    }
    pub(super) fn trigger_google_warmup_day(
        &mut self,
        ctx: &egui::Context,
        action: &super::warmup_plans_ui::PlanAction,
        transport: &str,
        force_session: bool,
    ) {
        let super::warmup_plans_ui::PlanAction::RunDay {
            scenario,
            account_entry_id,
            device_id,
            region,
            target_days,
            auth_route,
            strict_env,
            tg_notify,
            run_mode,
        } = action
        else {
            return;
        };
        if self.pending.is_some() {
            return;
        }
        let bindings = json!({ device_id: transport });
        let plan_req = if scenario == "instagram_warmup" {
            json!({
                "op": "plan",
                "scenario": "instagram_warmup",
                "version": "1.0.0",
                "params": {
                    "run_mode": run_mode,
                    "account_entry_id": account_entry_id,
                    "region": region,
                    "target_days": target_days,
                    "force_session": force_session,
                    "tg_notify": tg_notify,
                },
                "bindings": bindings,
            })
        } else {
            let params = json!({
                "run_mode": run_mode,
                "account_entry_id": account_entry_id,
                "region": region,
                "target_days": target_days,
                "auth_route": auth_route,
                "strict_env": strict_env,
                "force_session": force_session,
                "tg_notify": tg_notify,
            });
            json!({
                "op": "plan",
                "scenario": "google_warmup",
                "version": "1.3.0",
                "params": params,
                "bindings": bindings,
            })
        };
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.preparing = Some(plan_req.clone());
        self.checked_at = Some(std::time::Instant::now());
        self.message.clear();
        let ui_ctx = ctx.clone();
        thread::spawn(move || {
            let reply = match super::runner::handle(&plan_req) {
                Ok(planned) if planned["instance"].is_string() => {
                    let mut start_req = plan_req;
                    start_req["instance"] = planned["instance"].clone();
                    start_req["op"] = json!("start");
                    start_req["request_id"] = json!(format!(
                        "desktop-warmup-{}-{}",
                        std::process::id(),
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos()
                    ));
                    super::runner::handle(&start_req)
                        .unwrap_or_else(|e| json!({"error": e.to_string()}))
                }
                Ok(other) => other,
                Err(e) => json!({"error": e.to_string()}),
            };
            let _ = tx.send(reply);
            ui_ctx.request_repaint();
        });
    }

    pub(super) fn trigger_google_region_check(
        &mut self,
        ctx: &egui::Context,
        action: &super::warmup_plans_ui::PlanAction,
        transport: &str,
    ) {
        let super::warmup_plans_ui::PlanAction::CheckRegion {
            account_entry_id,
            device_id,
            region,
            submit_appeal,
            tg_notify,
        } = action
        else {
            return;
        };
        if self.pending.is_some() {
            return;
        }
        let params = json!({
            "account_entry_id": account_entry_id,
            "region": region,
            "submit_appeal": submit_appeal,
            "tg_notify": tg_notify,
        });
        let bindings = json!({ device_id: transport });
        let plan_req = json!({
            "op": "plan",
            "scenario": "google_region_check",
            "version": "1.0.0",
            "params": params,
            "bindings": bindings,
        });
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.preparing = Some(plan_req.clone());
        self.checked_at = Some(std::time::Instant::now());
        self.message.clear();
        let ui_ctx = ctx.clone();
        thread::spawn(move || {
            let reply = match super::runner::handle(&plan_req) {
                Ok(planned) if planned["instance"].is_string() => {
                    let mut start_req = plan_req;
                    start_req["instance"] = planned["instance"].clone();
                    start_req["op"] = json!("start");
                    start_req["request_id"] = json!(format!(
                        "desktop-region-{}-{}",
                        std::process::id(),
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos()
                    ));
                    super::runner::handle(&start_req)
                        .unwrap_or_else(|e| json!({"error": e.to_string()}))
                }
                Ok(other) => other,
                Err(e) => json!({"error": e.to_string()}),
            };
            let _ = tx.send(reply);
            ui_ctx.request_repaint();
        });
    }

    fn choose(&mut self, index: usize) {
        self.invalidate_plan();
        self.account_picker = None;
        self.report = None;
        self.workspace = true;
        self.retry = None;
        self.index = index;
        self.params = Value::Null;
        self.account_label = None;
        if !self.busy() {
            self.message.clear();
        }
    }
    pub(super) fn catalog(
        &mut self,
        ui: &mut egui::Ui,
        entering: bool,
        demo: bool,
        filter: &mut super::catalog::ModeFilter,
        search: &mut String,
    ) -> Option<super::catalog::Card> {
        self.load_catalog();
        let restore = entering.then(|| {
            self.last_card
                .unwrap_or_else(|| super::catalog::card(&self.catalog, super::catalog::MAIN[0].0))
        });
        let card = super::catalog::show(ui, &self.catalog, restore, demo, filter, search)?;
        if let super::catalog::Card::Run(index) = card {
            if self.busy() && self.preparing.is_none() {
                return (self.workspace || self.report.is_some()).then_some(card);
            }
            self.choose(index);
        } else {
            self.invalidate_plan();
        }
        self.last_card = Some(card);
        Some(card)
    }
    pub fn choose_phone_diagnostics(&mut self) {
        self.load_catalog();
        self.choose(
            self.catalog
                .iter()
                .position(|row| row["id"] == "full_diagnostics")
                .unwrap(),
        );
    }
    pub fn scripts(
        &mut self,
        ui: &mut egui::Ui,
        bindings: &Value,
        excluded: &std::collections::BTreeMap<String, &'static str>,
        allowed: bool,
        demo: Option<&mut super::history::History>,
        current: bool,
    ) {
        let s = &self.catalog[self.index];
        let fields = s["parameters"].as_object().unwrap();
        let requires_account = fields.contains_key("account_entry_id");
        let max_targets = s["max_targets"].as_u64().unwrap_or(20) as usize;
        let google = s["id"] == "google_warmup";
        let geo = s["id"] == "phone_geo_setup";
        let fresh = self.params.is_null();
        for (name, field) in fields {
            if fresh && matches!(name.as_str(), "region" | "auth_route") {
                // A new plan must not assume a country or how the owner signs in.
                self.params[name] = json!("");
            } else if self.params[name].is_null() {
                self.params[name] = field["default"].clone();
            }
        }
        if self.params.is_null() {
            self.params = json!({});
        }
        if google {
            self.params["force_session"] = json!(false);
        }

        let editable = !self.busy();
        ui.add_enabled_ui(editable, |ui| {
            if requires_account {
                ui.horizontal_wrapped(|ui| {
                    ui.weak("Аккаунт из Хранилища");
                    let chosen = self
                        .account_label
                        .as_ref()
                        .filter(|(id, _)| self.params["account_entry_id"] == *id);
                    if let Some((_, name)) = chosen {
                        ui.strong(name);
                    }
                    if ui
                        .button(if chosen.is_some() {
                            "Изменить…"
                        } else {
                            "Выбрать аккаунт…"
                        })
                        .clicked()
                    {
                        self.account_picker = Some(if demo.is_some() {
                            super::warmup_plans_ui::VaultAccountPicker::open_demo(
                                &droidhub_core::vault::DemoVault::default(),
                            )
                        } else {
                            super::warmup_plans_ui::VaultAccountPicker::open_disk(
                                &droidhub_core::paths::storage_dir().join("vault.dhv"),
                            )
                        });
                    }
                });
            }
            // Keep the remaining options in the request, even with the section closed.
            let (main, advanced): (&[&str], &[&str]) = match s["id"].as_str() {
                Some("google_warmup") => (
                    &["target_days", "region", "auth_route"],
                    &["strict_env", "tg_notify"],
                ),
                Some("instagram_warmup") => (&["target_days", "region"], &["tg_notify"]),
                Some("account_warmup") => (&["platform", "duration_cycles"], &["required_country"]),
                Some("full_diagnostics") => (&["min_battery", "check_control"], &[]),
                Some("phone_geo_setup") => (&["region"], &["check_network"]),
                Some("usb_diagnostics") => (&["check_frame"], &[]),
                Some("readiness") => (&["min_battery"], &[]),
                Some("package_check") => (&["package"], &[]),
                _ => (&[], &[]),
            };
            for &name in main {
                parameter(ui, name, &fields[name], &mut self.params[name]);
            }
            if !advanced.is_empty() {
                egui::CollapsingHeader::new("Дополнительные настройки")
                    .id_salt(("extra-settings", self.index))
                    .show(ui, |ui| {
                        for &name in advanced {
                            parameter(ui, name, &fields[name], &mut self.params[name]);
                        }
                    });
            }
        });
        if let Some(mut picker) = self.account_picker.take() {
            let (closed, chosen) = picker.show(ui.ctx());
            if let Some(entry_id) = chosen {
                self.account_label = picker
                    .label_for(&entry_id)
                    .map(|name| (entry_id.clone(), account_name(&name)));
                self.params["account_entry_id"] = json!(entry_id);
                self.message.clear();
            }
            if !closed {
                self.account_picker = Some(picker);
            }
        }
        if google {
            ui.weak("Для следующих сеансов оставьте DroidHub открытым, компьютер включённым без перехода в сон, а телефон подключённым по USB. Пропущенные дни не засчитываются.");
        }
        if geo && self.params["check_network"] == true {
            ui.label("Для проверки страны телефон отправит запрос на api.country.is. Сервис увидит внешний IP-адрес.");
        }
        if s["id"] == "settings_check" || self.params["check_control"] == true {
            ui.label("Проверка откроет настройки Android. Если прошлое открытие не подтверждено, DroidHub только проверит текущее окно.");
        }
        if s["id"] == "package_check" {
            ui.weak("Скопируйте код из ссылки на приложение в Google Play после id=. Например, com.android.settings — настройки телефона.");
        }
        let mut request = json!({"op":"plan","scenario":s["id"],"version":s["version"],"params":self.params,"bindings":bindings});
        if let Some(retry) = &self.retry {
            // Preserve the exact parameter set of journals predating check_network.
            if s["id"] == "phone_geo_setup"
                && retry["params"].get("check_network").is_none()
                && request["params"]["check_network"] == false
            {
                request["params"]
                    .as_object_mut()
                    .unwrap()
                    .remove("check_network");
            }
            let changed = ["scenario", "version", "params", "bindings"]
                .iter()
                .any(|key| retry[*key] != request[*key]);
            if changed || ui.button("Отменить повтор").clicked() {
                self.retry = None;
                self.plan = None;
                self.message = "Повтор отменён. Следующий запуск будет самостоятельным.".into();
            } else {
                request["parent_run_id"] = retry["parent_run_id"].clone();
                ui.label("Повтор с прежними настройками на том же телефоне");
            }
        }
        if self.retry.is_none() && !excluded.is_empty() {
            request["excluded"] = json!(excluded);
        }
        let count = bindings.as_object().unwrap().len();
        let account = self
            .account_label
            .as_ref()
            .filter(|(id, _)| {
                self.params["account_entry_id"] == *id
                    && id.len() == 32
                    && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
            .map(|(_, label)| label.as_str());
        let title = super::catalog::title(s);
        let summary = confirmation(title, &self.phone_names, bindings, account, &self.params);
        let warning = if count == 0 {
            Some(if excluded.is_empty() {
                "Выберите телефон для запуска."
            } else {
                "Выберите телефон заново, чтобы подтвердить запуск."
            })
        } else if count > max_targets {
            Some(if max_targets == 1 {
                "Для этого скрипта выберите только один телефон."
            } else {
                "За один раз можно выбрать до 20 телефонов."
            })
        } else if !current {
            Some("Проверьте подключение по USB и выберите телефоны заново.")
        } else if requires_account && account.is_none() {
            Some("Выберите аккаунт. Если его нет в списке, добавьте его в Хранилище.")
        } else if (google || geo) && self.params["region"] == "" {
            Some("Выберите страну.")
        } else if google && self.params["auth_route"] == "" {
            Some("Выберите способ входа в Google.")
        } else if s["id"] == "package_check"
            && !self.params["package"]
                .as_str()
                .is_some_and(droidhub_core::usb::valid_package)
        {
            Some(
                "Проверьте код приложения. Он должен содержать точку и не может содержать пробелы.",
            )
        } else {
            None
        };
        let simulated = demo.is_some() && super::history::can_simulate(&request);
        let ready = warning.is_none()
            && self.account_picker.is_none()
            && (simulated || (allowed && demo.is_none()));
        if demo.is_none() {
            self.check_scope(&request, ready);
        }
        if !simulated || !ready || self.demo_confirmation.as_ref() != Some(&request) {
            self.demo_confirmation = None;
        }
        ui.separator();
        if let Some(warning) = warning {
            ui.colored_label(crate::chrome::colors().warning, warning);
        }
        let mut confirmed = if demo.is_some() {
            self.demo_confirmation.is_some()
        } else {
            self.plan.is_some()
        };
        if ui
            .add_enabled(
                ready && !self.busy(),
                egui::Checkbox::new(&mut confirmed, summary),
            )
            .changed()
        {
            if demo.is_some() {
                self.demo_confirmation = confirmed.then(|| request.clone());
            } else if confirmed {
                self.submit(ui, request.clone());
            } else {
                self.invalidate_plan();
                self.message.clear();
            }
        }
        let can_start = ready && confirmed && !self.busy();
        let start = ui
            .horizontal_wrapped(|ui| {
                let label = if demo.is_some() {
                    "Запустить демо"
                } else {
                    "Запустить"
                };
                let clicked = ui
                    .add_enabled(
                        can_start,
                        crate::chrome::primary_if(
                            can_start,
                            egui::RichText::new(label).font(super::chrome::bold(ui, 13.5)),
                        )
                        .min_size(egui::vec2(110., 30.)),
                    )
                    .clicked();
                if self.preparing.is_some() {
                    ui.spinner();
                    ui.weak("Проверяем подключение по USB…");
                    if ui.button("Отменить проверку").clicked() {
                        self.invalidate_plan();
                        self.message.clear();
                    }
                } else if self.plan.is_some() {
                    ui.weak("Подключение по USB проверено.");
                } else if self.busy() {
                    ui.spinner();
                    ui.weak("Ждём ответа…");
                }
                clicked
            })
            .inner;
        if let Some(history) = demo {
            if !simulated {
                ui.weak("В демо можно запустить только проверки без управления телефоном.");
            } else {
                ui.weak("В демо используются вымышленные данные. Отчёты хранятся до закрытия приложения.");
            }
            if start && self.demo_confirmation.take() == Some(request.clone()) && current {
                if let Some(view) = history.simulate(&request) {
                    self.open_report(view);
                }
                ui.ctx().request_repaint();
            }
            return;
        }
        if start {
            let mut req = request;
            req["instance"] = self.plan.take().unwrap()["instance"].clone();
            req["op"] = json!("start");
            req["request_id"] = json!(format!(
                "desktop-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            self.submit(ui, req);
        }
    }
}

#[test]
fn phone_shortcut_clears_previous_plan_without_starting() {
    let mut actions = Actions {
        params: json!({"package":"a.b"}),
        plan: Some(json!({"old":true})),
        ..Default::default()
    };
    actions.choose_phone_diagnostics();
    assert_eq!(actions.catalog[actions.index]["id"], "full_diagnostics");
    assert!(actions.params.is_null() && actions.plan.is_none() && actions.pending.is_none());
}

#[test]
fn retry_restores_parameters_without_dispatch_and_rejects_replacement() {
    let mut actions = Actions::default();
    let mut req = json!({"scenario":"readiness","version":"1.0.0","params":{"min_battery":48},"bindings":{"a":"3"},"parent_run_id":"base"});
    assert!(actions
        .prepare_retry(Ok(req.clone()), &json!({"a":"4"}))
        .is_err());
    assert!(actions
        .prepare_retry(Ok(req.clone()), &json!({"a":"3","b":"4"}))
        .is_err());
    actions
        .prepare_retry(Ok(req.clone()), &req["bindings"])
        .unwrap();
    assert_eq!(actions.params["min_battery"], 48);
    assert!(actions.pending.is_none() && actions.plan.is_none());
    actions.plan = Some(json!({"instance":"previous"}));
    assert!(actions
        .prepare_retry(Err("Журнал изменён".into()), &req["bindings"])
        .is_err());
    assert!(actions.retry.is_none() && actions.plan.is_none());
    actions
        .prepare_retry(Ok(req.clone()), &req["bindings"])
        .unwrap();
    actions.choose_phone_diagnostics();
    assert!(actions.retry.is_none());
    req["version"] = json!("1.2.3");
    assert!(actions
        .prepare_retry(Ok(req.clone()), &req["bindings"])
        .is_err());
}

#[test]
fn scope_cannot_survive_edits_timeout_or_late_reply() {
    let req = json!({"params":{"min_battery":20},"bindings":{"a":"3"}});
    let mut changed = req.clone();
    changed["params"]["min_battery"] = json!(30);
    let response = json!({"request":req,"instance":"native-usb"});
    let mut actions = Actions {
        plan: Some(response.clone()),
        ..Default::default()
    };
    actions.check_scope(&req, true);
    assert!(actions.plan.is_some());
    actions.check_scope(&changed, true);
    assert!(actions.plan.is_none());
    actions.plan = Some(response.clone());
    actions.checked_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(60));
    actions.check_scope(&req, true);
    assert!(actions.plan.is_none());
    let (tx, rx) = mpsc::channel();
    actions.pending = Some(rx);
    actions.preparing = Some(req.clone());
    tx.send(response).unwrap();
    actions.check_scope(&changed, true);
    actions.poll();
    assert!(!actions.busy() && actions.plan.is_none());
}

#[test]
fn registration_opens_report_once_and_catalog_replaces_it() {
    let mut actions = Actions::default();
    actions.choose_phone_diagnostics();
    let (tx, rx) = mpsc::channel();
    actions.pending = Some(rx);
    tx.send(json!({"run_id":"rust-10-1"})).unwrap();
    actions.poll();
    assert!(actions.report.is_some() && actions.workspace_title().is_none());
    assert_eq!(actions.run, "rust-10-1");
    actions.choose_phone_diagnostics();
    actions.poll();
    assert!(actions.report.is_none() && actions.workspace_title().is_some());
}

#[test]
fn parameter_form_restores_each_scenario_without_dispatch() {
    let ctx = egui::Context::default();
    let mut actions = Actions::default();
    actions.load_catalog();
    for i in 0..actions.catalog.len() {
        actions.choose(i);
        let expected = actions.catalog[i]["parameters"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, field)| {
                let default = if matches!(key.as_str(), "region" | "auth_route") {
                    json!("")
                } else {
                    field["default"].clone()
                };
                (key.clone(), default)
            })
            .collect::<serde_json::Map<String, Value>>();
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                actions.scripts(ui, &json!({}), &Default::default(), false, None, false);
            });
        });
        assert_eq!(actions.params, Value::Object(expected));
        assert!(!actions.busy() && actions.plan.is_none());
    }
}

#[test]
fn google_warmup_form_enforces_single_target_and_has_vault_picker() {
    let mut actions = Actions::default();
    actions.load_catalog();
    let idx = actions
        .catalog
        .iter()
        .position(|s| s["id"] == "google_warmup")
        .unwrap();
    actions.choose(idx);
    let ctx = egui::Context::default();
    let mut hit_warning = false;
    let _ = ctx.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            actions.scripts(
                ui,
                &json!({"A": "1", "B": "2"}),
                &Default::default(),
                true,
                None,
                true,
            );
            hit_warning = actions.catalog[idx]["max_targets"] == 1;
        });
    });
    assert!(hit_warning);
    assert!(actions.plan.is_none());
}

#[test]
fn account_warmup_form_enforces_single_target_and_requires_account_id() {
    let mut actions = Actions::default();
    actions.load_catalog();
    let idx = actions
        .catalog
        .iter()
        .position(|s| s["id"] == "account_warmup")
        .unwrap();
    actions.choose(idx);
    assert_eq!(actions.catalog[idx]["max_targets"], 1);
    let ctx = egui::Context::default();
    let output = ctx.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            actions.scripts(
                ui,
                &json!({"A": "1"}),
                &Default::default(),
                true,
                None,
                true,
            );
        });
    });
    let texts: Vec<String> = output
        .shapes
        .into_iter()
        .filter_map(|s| match s.shape {
            egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|t| t == "Выбрать аккаунт…"));
    assert!(texts.iter().any(|t| t.contains("Выберите аккаунт.")));
    assert!(actions.plan.is_none());
}
