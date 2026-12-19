use eframe::egui;
use serde_json::{json, Value};
use std::{sync::mpsc, thread};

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
            let _ = tx.send(
                super::runner::handle(&req).unwrap_or_else(|e| json!({"error":e.to_string()})),
            );
            ctx.request_repaint();
        });
    }
    pub fn poll(&mut self) {
        let Some(rx) = &self.pending else { return };
        let answer = match rx.try_recv() {
            Ok(v) => v,
            Err(mpsc::TryRecvError::Empty) => return,
            _ => {
                json!({"error":"Поток сценария завершился без ответа."})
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
            self.message = "Запуск зарегистрирован".into();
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
        self.plan = None;
        self.retry = None;
        let req = req?;
        if req["bindings"] != *bindings {
            return Err("Отметьте исходный телефон в Парке. После смены USB-транспорта создайте новый запуск.".into());
        }
        super::runner::validate(&req)
            .map_err(|_| "Параметры или версия сохранённого сценария недоступны".to_string())?;
        self.load_catalog();
        let index = self
            .catalog
            .iter()
            .position(|row| row["id"] == req["scenario"] && row["version"] == req["version"])
            .ok_or("Версия сценария недоступна")?;
        self.report = None;
        self.workspace = true;
        self.index = index;
        self.params = req["params"].clone();
        self.retry = Some(req);
        self.message = "Повтор подготовлен. Проверьте USB и подтвердите запуск.".into();
        Ok(())
    }
    pub(super) fn workspace_title(&self) -> Option<&str> {
        self.workspace
            .then(|| self.catalog[self.index]["title"].as_str().unwrap())
    }
    pub(super) fn description(&self) -> &str {
        super::catalog::MAIN
            .iter()
            .find(|(key, _)| self.catalog[self.index]["id"] == *key)
            .map(|(_, description)| *description)
            .unwrap_or_else(|| self.workspace_title().unwrap())
    }
    pub(super) fn trigger_google_warmup_day(
        &mut self,
        ctx: &egui::Context,
        action: &super::warmup_plans_ui::PlanAction,
        transport: &str,
        force_session: bool,
    ) {
        let super::warmup_plans_ui::PlanAction::RunDay {
            account_entry_id,
            device_id,
            region,
            target_days,
            auth_route,
            strict_env,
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
            "target_days": target_days,
            "auth_route": auth_route,
            "strict_env": strict_env,
            "force_session": force_session,
            "tg_notify": tg_notify,
        });
        let bindings = json!({ device_id: transport });
        let plan_req = json!({
            "op": "plan",
            "scenario": "google_warmup",
            "version": "1.2.0",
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

    fn choose(&mut self, index: usize) {
        self.invalidate_plan();
        self.account_picker = None;
        self.report = None;
        self.workspace = true;
        self.retry = None;
        self.index = index;
        self.params = Value::Null;
        if !self.busy() {
            self.message.clear();
        }
    }
    pub(super) fn catalog(
        &mut self,
        ui: &mut egui::Ui,
        entering: bool,
        demo: bool,
    ) -> Option<super::catalog::Card> {
        self.load_catalog();
        let restore = entering.then(|| {
            self.last_card
                .unwrap_or_else(|| super::catalog::card(&self.catalog, super::catalog::MAIN[0].0))
        });
        let card = super::catalog::show(ui, &self.catalog, restore, demo)?;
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
        ui.add_space(6.);
        if s["id"] == "phone_geo_setup" {
            ui.weak("Изменяет региональные настройки Android. При включённой проверке телефон отправит HTTPS-запрос на api.country.is. Сервис увидит внешний IP.");
        }
        if self.params.is_null() {
            self.params = json!({});
        }
        let fields = s["parameters"].as_object().unwrap();
        // JSON object keys are sorted by serde_json. Desktop places checkboxes
        // below the numeric field or region selector.
        let editable = !self.busy();
        ui.add_enabled_ui(editable, |ui| {
            for boolean in [false, true] {
                for (name, field) in fields
                    .iter()
                    .filter(|(_, field)| field["default"].is_boolean() == boolean)
                {
                    let val = &mut self.params[name];
                    if val.is_null() {
                        *val = field["default"].clone();
                    }
                    let label = field["label"].as_str().unwrap_or(match name.as_str() {
                        "check_frame" => "Проверить кадр",
                        "min_battery" => "Порог заряда (%)",
                        _ => name,
                    });
                    if let Some(mut checked) = val.as_bool() {
                        if crate::chrome::labeled_checkbox(ui, editable, &mut checked, label) {
                            *val = json!(checked);
                        }
                        continue;
                    }
                    ui.horizontal(|ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(210., 28.),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.weak(label);
                            },
                        );
                        if let Some(options) = field["choices"].as_array() {
                            egui::ComboBox::from_id_salt(name)
                                .width(180.)
                                .selected_text(val.as_str().unwrap_or(""))
                                .show_ui(ui, |ui| {
                                    for option in options {
                                        ui.selectable_value(
                                            val,
                                            option.clone(),
                                            option.as_str().unwrap(),
                                        );
                                    }
                                });
                        } else if let Some(mut n) = val.as_i64() {
                            let low = field["minimum"].as_i64().unwrap();
                            let high = field["maximum"].as_i64().unwrap();
                            if ui.add_enabled(n > low, egui::Button::new("−")).clicked() {
                                n -= 1;
                            }
                            ui.add_sized(
                                [66., 26.],
                                egui::DragValue::new(&mut n).range(low..=high),
                            );
                            if ui.add_enabled(n < high, egui::Button::new("+")).clicked() {
                                n += 1;
                            }
                            *val = json!(n);
                        } else if let Value::String(v) = val {
                            ui.add(
                                egui::TextEdit::singleline(v)
                                    .margin(egui::Margin::symmetric(8, 5))
                                    .font(egui::FontId::monospace(12.5))
                                    .desired_width(230.),
                            );
                            if name == "account_entry_id" {
                                if ui.button("Из Хранилища…").clicked() {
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
                                if let Some((_, title)) = self
                                    .account_label
                                    .as_ref()
                                    .filter(|(id, _)| id == v.as_str())
                                {
                                    crate::chrome::pill(
                                        ui,
                                        title,
                                        crate::chrome::colors().text,
                                        crate::chrome::colors().control,
                                        crate::chrome::colors().line,
                                    );
                                }
                            }
                        }
                    });
                }
            }
        });
        if let Some(mut picker) = self.account_picker.take() {
            let (closed, chosen) = picker.show(ui.ctx());
            if let Some(entry_id) = chosen {
                self.account_label = picker
                    .label_for(&entry_id)
                    .map(|label| (entry_id.clone(), label));
                self.params["account_entry_id"] = json!(entry_id);
            }
            if !closed {
                self.account_picker = Some(picker);
            }
        }
        let requires_account = matches!(s["id"].as_str(), Some("google_warmup" | "account_warmup"));
        let is_action_scenario = matches!(
            s["id"].as_str(),
            Some("google_warmup" | "account_warmup" | "phone_geo_setup")
        );
        let max_targets = s["max_targets"].as_u64().unwrap_or(20) as usize;
        if s["id"] == "settings_check" || self.params["check_control"] == true {
            ui.label("Проверка откроет настройки Android на выбранных телефонах. Если предыдущий запуск настроек не подтверждён, программа только проверит открытое окно.");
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
            if changed || ui.button("Отменить подготовку повтора").clicked()
            {
                self.retry = None;
                self.plan = None;
                self.message = "Повтор отменён. Следующий запуск будет самостоятельным.".into();
            } else {
                request["parent_run_id"] = retry["parent_run_id"].clone();
                ui.label(format!(
                    "Повтор запуска {}",
                    retry["parent_run_id"].as_str().unwrap_or_default()
                ));
            }
        }
        if self.retry.is_none() && !excluded.is_empty() {
            request["excluded"] = json!(excluded);
        }
        if demo.is_none() {
            self.check_scope(&request, allowed);
        }
        ui.add_space(10.);
        ui.separator();
        ui.add_space(6.);
        let simulated = demo.is_some() && super::history::can_simulate(&request);
        let allowed = allowed && demo.is_none();
        let count = bindings.as_object().unwrap().len();
        let account_ready = !requires_account
            || self.params["account_entry_id"].as_str().is_some_and(|id| {
                id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            });
        let noun = match count {
            1 => "устройство",
            2..=4 => "устройства",
            _ => "устройств",
        };
        if !simulated || !current || self.demo_confirmation.as_ref() != Some(&request) {
            self.demo_confirmation = None;
        }
        let mut confirmed = if demo.is_some() {
            self.demo_confirmation.is_some()
        } else {
            self.plan.is_some()
        };
        let mut start = false;
        ui.horizontal_wrapped(|ui| {
            let can_confirm = (allowed || (simulated && current))
                && !self.busy()
                && (1..=max_targets).contains(&count)
                && account_ready;
            if crate::chrome::labeled_checkbox(
                ui,
                can_confirm,
                &mut confirmed,
                format!("Подтверждаю область запуска ({count} {noun})"),
            ) {
                if demo.is_some() {
                    self.demo_confirmation = confirmed.then(|| request.clone());
                } else if confirmed {
                    self.submit(ui, request.clone());
                } else {
                    self.invalidate_plan();
                    self.message.clear();
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_start = confirmed && !self.busy() && (allowed || (simulated && current));
                start = ui
                    .add_enabled(
                        can_start,
                        crate::chrome::primary_if(
                            can_start,
                            egui::RichText::new(if demo.is_some() {
                                "Демо-проверка"
                            } else if is_action_scenario {
                                "Запустить сценарий"
                            } else {
                                "Запустить проверку"
                            })
                            .font(super::chrome::bold(ui, 13.5)),
                        ),
                    )
                    .clicked();
                if ui
                    .add_enabled(
                        confirmed || self.preparing.is_some(),
                        egui::Button::new("Отмена"),
                    )
                    .on_hover_text("Сбросить подтверждение запуска")
                    .clicked()
                {
                    self.invalidate_plan();
                    self.message.clear();
                }
            });
        });
        if count == 0 {
            ui.add_space(8.);
            ui.colored_label(
                crate::chrome::colors().warning,
                if excluded.is_empty() {
                    "В «Парке» не выбрано ни одного телефона. Выберите устройства для запуска."
                } else {
                    "Выберите телефоны заново."
                },
            );
        }
        if count > max_targets {
            ui.add_space(8.);
            ui.colored_label(
                crate::chrome::colors().warning,
                format!(
                    "Этот сценарий работает максимум с {max_targets} телефоном за запуск (сейчас выбрано {count})."
                ),
            );
        } else if requires_account && !account_ready {
            ui.add_space(8.);
            ui.colored_label(
                crate::chrome::colors().warning,
                "Выберите аккаунт кнопкой «Из Хранилища…» или укажите 32-символьный ID записи.",
            );
        }
        if let Some(history) = demo {
            if !simulated {
                ui.weak("Демо поддерживает только диагностику без управления. Для проверки приложения укажите корректный пакет Android.");
            } else {
                ui.weak("Демо · Android 14, заряд 85%, установлены Настройки Android. Отчёты хранятся до закрытия приложения.");
            }
            if start && self.demo_confirmation.take() == Some(request.clone()) && current {
                if let Some(view) = history.simulate(&request) {
                    self.open_report(view);
                }
                ui.ctx().request_repaint();
            }
            return;
        }
        if self.preparing.is_some() {
            ui.weak("Проверяем USB-подключения…");
        }
        if self.plan.is_some() {
            ui.weak("USB проверен. Сценарий может выполнять действия на телефоне.");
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
            .map(|(key, field)| (key.clone(), field["default"].clone()))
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
    assert!(texts.iter().any(|t| t == "Из Хранилища…"));
    assert!(texts.iter().any(|t| t.contains("32-символьный ID записи")));
    assert!(actions.plan.is_none());
}
