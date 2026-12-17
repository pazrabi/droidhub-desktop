use eframe::egui;
use serde_json::{json, Value};
use std::{sync::mpsc, thread};

#[derive(Default)]
pub struct Actions {
    pending: Option<mpsc::Receiver<Value>>,
    preparing: bool,
    pub message: String,
    plan: Option<Value>,
    retry: Option<Value>,

    pub(super) run: String,
    index: usize,
    params: Value,
    catalog: Vec<Value>,
}

impl Actions {
    pub(super) fn invalidate_plan(&mut self) {
        if self.preparing {
            self.pending = None;
            self.preparing = false;
        }
        if self.plan.take().is_some() {
            self.message = "После паузы повторите проверку USB.".into();
        }
    }
    pub(super) fn submit(&mut self, ui: &egui::Ui, req: Value) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.preparing = req["op"] == "plan";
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
        self.preparing = false;
        if let Some(error) = answer["error"].as_str() {
            self.message = error.into();
        } else if answer["instance"].is_string() {
            self.plan = Some(answer);
        } else if let Some(id) = answer["run_id"].as_str() {
            self.run = id.into();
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
    fn load_catalog(&mut self) {
        if self.catalog.is_empty() {
            self.catalog = serde_json::from_str::<Value>(include_str!("../../../scenarios.json"))
                .unwrap()["scenarios"]
                .as_array()
                .unwrap()
                .clone();
        }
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
            return Err("Выберите в Парке только исходный телефон. После смены USB-транспорта создайте новый запуск.".into());
        }
        super::runner::validate(&req)
            .map_err(|_| "Параметры или версия сохранённого сценария недоступны".to_string())?;
        self.load_catalog();
        let index = self
            .catalog
            .iter()
            .position(|row| row["id"] == req["scenario"] && row["version"] == req["version"])
            .ok_or("Версия сценария недоступна")?;
        self.index = index;
        self.params = req["params"].clone();
        self.retry = Some(req);
        self.message = "Повтор подготовлен. Проверьте USB и подтвердите запуск.".into();
        Ok(())
    }
    pub fn choose_phone_diagnostics(&mut self) {
        self.load_catalog();
        self.retry = None;
        self.index = self
            .catalog
            .iter()
            .position(|row| row["id"] == "phone_diagnostics")
            .expect("built-in phone diagnostics");
        self.params = Value::Null;
        self.plan = None;
    }
    pub fn scripts(&mut self, ui: &mut egui::Ui, bindings: &Value, allowed: bool) {
        self.load_catalog();
        let old = self.index;
        egui::ComboBox::from_id_salt("scenario")
            .width(340.)
            .selected_text(self.catalog[old]["title"].as_str().unwrap())
            .show_ui(ui, |ui| {
                for (i, s) in self.catalog.iter().enumerate() {
                    ui.selectable_value(
                        &mut self.index,
                        i,
                        format!(
                            "{} · {}",
                            s["title"].as_str().unwrap(),
                            s["id"].as_str().unwrap()
                        ),
                    );
                }
            });
        let s = &self.catalog[self.index];
        if old != self.index {
            self.params = Value::Null;
        }
        ui.weak(format!(
            "{}   v{}",
            s["id"].as_str().unwrap(),
            s["version"].as_str().unwrap()
        ));
        if s["id"] == "phone_geo_setup" {
            ui.weak("Изменяет региональные настройки Android. При включённой проверке телефон отправит HTTPS-запрос на api.country.is. Сервис увидит внешний IP.");
        }
        if self.params.is_null() {
            self.params = json!({});
        }
        for (name, field) in s["parameters"].as_object().unwrap() {
            let val = &mut self.params[name];
            if val.is_null() {
                *val = field["default"].clone();
            }
            ui.horizontal(|ui| {
                ui.label(field["label"].as_str().unwrap_or(match name.as_str() {
                    "check_frame" => "Проверить кадр",
                    "min_battery" => "Порог заряда (%)",
                    _ => name,
                }));
                if let Some(options) = field["choices"].as_array() {
                    egui::ComboBox::from_id_salt(name)
                        .selected_text(val.as_str().unwrap_or(""))
                        .show_ui(ui, |ui| {
                            for option in options {
                                ui.selectable_value(val, option.clone(), option.as_str().unwrap());
                            }
                        });
                } else if let Some(mut b) = val.as_bool() {
                    ui.checkbox(&mut b, "");
                    *val = json!(b);
                } else if let Some(mut n) = val.as_i64() {
                    ui.add(egui::DragValue::new(&mut n).range(
                        field["minimum"].as_i64().unwrap()..=field["maximum"].as_i64().unwrap(),
                    ));
                    *val = json!(n);
                } else if let Value::String(v) = val {
                    ui.text_edit_singleline(v);
                }
            });
        }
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
        if self.plan.as_ref().is_some_and(|p| p["request"] != request) {
            self.plan = None;
        }
        ui.separator();
        ui.label(format!(
            "Выбраны: {}",
            bindings
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
        if self.plan.is_some() && allowed {
            ui.label("USB проверен. Сценарий может выполнять действия на телефоне.");
            if ui
                .add_enabled(
                    self.pending.is_none(),
                    egui::Button::new("Подтвердить и запустить"),
                )
                .clicked()
            {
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
        } else if ui
            .add_enabled(
                allowed && self.pending.is_none() && !bindings.as_object().unwrap().is_empty(),
                egui::Button::new("Проверить USB перед запуском"),
            )
            .clicked()
        {
            self.submit(ui, request);
        }
        if !self.run.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.monospace(&self.run);
                if ui
                    .add_enabled(!self.busy(), egui::Button::new("Проверить статус"))
                    .clicked()
                {
                    self.submit(ui, json!({"op":"status","run_id":self.run}));
                }
            });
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
    assert_eq!(actions.catalog[actions.index]["id"], "phone_diagnostics");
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
