//! Local read-only monitoring, independent of the visible tab.
use droidhub_core::{
    pilot_usb,
    watchdog::{self, Config},
};
use eframe::egui;
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, SystemTime},
};

type Devices = BTreeMap<String, String>;
#[derive(Default)]
struct Readings {
    rows: Vec<Value>,
    changed: VecDeque<(SystemTime, usize, Value)>,
    updated: Option<SystemTime>,
    error: Option<&'static str>,
}
impl Readings {
    fn apply(&mut self, data: Value, now: SystemTime) {
        let Some(rows) = data["devices"].as_array() else {
            self.error = Some("Не удалось прочитать результаты");
            return;
        };
        for (i, r) in rows.iter().enumerate() {
            let issues = &r["issues"];
            if self.rows.get(i).map_or_else(
                || issues.as_array().is_some_and(|a| !a.is_empty()),
                |old| old["issues"] != *issues,
            ) {
                self.changed.push_front((now, i, issues.clone()));
                self.changed.truncate(100);
            }
        }
        self.rows = rows.clone();
        self.updated = Some(now);
    }
    fn badge(&self, now: SystemTime, period: u64) -> String {
        if self.error.is_some() {
            return "Наблюдение прервано".into();
        }
        let Some(at) = self.updated else {
            return "Первая проверка…".into();
        };
        if now
            .duration_since(at)
            .map_or(true, |d| d.as_secs() > period * 2 + 10)
        {
            return "Данные устарели".into();
        }
        let alarms = self
            .rows
            .iter()
            .filter(|v| v["issues"].as_array().is_none_or(|a| !a.is_empty()))
            .count();
        if alarms == 0 {
            format!("Под наблюдением {}", self.rows.len())
        } else {
            format!("Требуют внимания {alarms} из {}", self.rows.len())
        }
    }
}
struct Active {
    config: Config,
    stop: Arc<AtomicBool>,
    data: Arc<Mutex<Readings>>,
    worker: thread::JoinHandle<()>,
}
impl Active {
    fn start(ctx: egui::Context, config: Config, expected: Devices) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let data = Arc::new(Mutex::new(Readings::default()));
        let cancel = Arc::clone(&stop);
        let shared = Arc::clone(&data);
        let cfg = config.clone();
        let worker = thread::spawn(move || {
            let inventory = droidhub_core::scan(false)
                .ok()
                .and_then(|rows| pilot_usb::targets(&rows, &cfg.devices).ok());
            if inventory.as_ref() != Some(&expected) {
                shared.lock().unwrap().error =
                    Some("Подключения изменились. Откройте «Телефоны» и повторите выбор.");
                ctx.request_repaint();
                return;
            }
            let input = super::history::storage_dir().join("device-input");
            while !cancel.load(Ordering::Acquire) {
                let report = watchdog::check(&cfg, &input, &cancel);
                if cancel.load(Ordering::Acquire) || report["cancelled"] == true {
                    break;
                }
                shared.lock().unwrap().apply(report, SystemTime::now());
                ctx.request_repaint();
                watchdog::wait_for_poll(cfg.poll_seconds, &cancel);
            }
            ctx.request_repaint();
        });
        Self {
            config,
            stop,
            data,
            worker,
        }
    }
    fn cancel(&self) {
        self.stop.store(true, Ordering::Release);
        self.worker.thread().unpark();
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub(super) struct Health {
    min: u8,
    max: u8,
    interval: u64,
    active: Option<Active>,
    confirmed: Option<(Config, Devices)>,
}
impl Default for Health {
    fn default() -> Self {
        Self {
            min: 15,
            max: 45,
            interval: 30,
            active: None,
            confirmed: None,
        }
    }
}
pub(super) fn issues(v: &Value) -> String {
    let Some(items) = v.as_array() else {
        return "Нет данных".into();
    };
    if items.is_empty() {
        return "В норме".into();
    }
    items
        .iter()
        .map(|value| match value.as_str().unwrap_or_default() {
            "BATTERY_OVERHEAT" => "Перегрев",
            "BATTERY_LOW" => "Низкий заряд",
            "BATTERY_UNKNOWN" => "Нет данных батареи",
            "NETWORK_UNAVAILABLE" => "Не удалось подтвердить сеть или прочитать профиль",
            "PROXY_MISMATCH" => "Системный HTTP-прокси не совпадает с профилем",
            "V2BOX_MISSING" => "V2Box не установлен",
            "V2BOX_INACTIVE" => "Не подтверждено подключение VPN",
            "USB_DISCONNECTED" => "Нет USB",
            "USB_SESSION_CHANGED" => "Подключение изменилось",
            "ADB_UNAUTHORIZED" => "Требуется разрешение USB",
            "ADB_UNAVAILABLE" => "ADB недоступен",
            "INPUT_RECONCILE" => "Проверьте последнюю команду",
            "INPUT_JOURNAL_UNAVAILABLE" => "Журнал команд недоступен",
            _ => "Неизвестная ошибка",
        })
        .collect::<Vec<_>>()
        .join(" · ")
}
impl Health {
    pub(super) fn badge(&self, ui: &mut egui::Ui) -> bool {
        let Some(a) = &self.active else { return false };
        ui.ctx().request_repaint_after(Duration::from_secs(2));
        let text = if a.worker.is_finished() {
            "Наблюдение остановлено".into()
        } else if a.stop.load(Ordering::Acquire) {
            "Остановка…".into()
        } else {
            a.data.lock().map_or_else(
                |_| "Ошибка наблюдения".into(),
                |s| s.badge(SystemTime::now(), a.config.poll_seconds),
            )
        };
        ui.small_button(text)
            .on_hover_text("Диагностика · Наблюдение за телефонами")
            .clicked()
    }
    pub(super) fn show(&mut self, ui: &mut egui::Ui, selected: &Devices, names: &Devices) {
        let name = |serial: &str| names.get(serial).map(String::as_str).unwrap_or("Телефон");
        if let Some(active) = &self.active {
            ui.strong("Наблюдение за телефонами");
            if active.worker.is_finished() {
                if ui.button("Завершить просмотр").clicked() {
                    self.active = None;
                    return;
                }
            } else if ui
                .add_enabled(
                    !active.stop.load(Ordering::Acquire),
                    egui::Button::new("Остановить наблюдение"),
                )
                .clicked()
            {
                active.cancel();
            }
            let Ok(s) = active.data.lock() else {
                ui.label("Ошибка наблюдения");
                return;
            };
            if let Some(e) = s.error {
                ui.label(e);
                return;
            }
            let config = &active.config;
            if let Some(at) = s.updated {
                ui.weak(format!(
                    "Последняя проверка {} с назад",
                    at.elapsed().unwrap_or_default().as_secs()
                ));
            }
            for (i, serial) in config.devices.iter().enumerate() {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(name(serial)).on_hover_text(serial);
                    if let Some(row) = s.rows.get(i) {
                        if let Some(n) = row["level"].as_u64() {
                            ui.label(format!("{n}%"));
                        }
                        if let Some(n) = row["temperature_c"].as_f64() {
                            ui.label(format!("{n:.1} °C"));
                        }
                        ui.label(issues(&row["issues"]));
                    } else {
                        ui.spinner();
                    }
                });
            }
            ui.collapsing(
                "Последние изменения и условия проверки",
                |ui| {
                    ui.label(format!(
                        "Каждые {} с · минимальный заряд {}% · перегрев от {} °C",
                        config.poll_seconds, config.min_battery, config.max_temperature
                    ));
                    for (at, i, codes) in &s.changed {
                        if let Some(serial) = config.devices.get(*i) {
                            ui.label(format!(
                                "{} с назад · {} · {}",
                                at.elapsed().unwrap_or_default().as_secs(),
                                name(serial),
                                issues(codes)
                            ))
                            .on_hover_text(serial);
                        }
                    }
                },
            );
            return;
        }
        let config = Config {
            devices: selected.keys().cloned().collect(),
            min_battery: self.min,
            max_temperature: self.max,
            poll_seconds: self.interval,
        };
        if self
            .confirmed
            .as_ref()
            .is_some_and(|(c, devices)| *c != config || devices != selected)
        {
            self.confirmed = None;
        }
        ui.collapsing("Наблюдение за телефонами", |ui| {
            ui.label("Пока DroidHub открыт, он проверяет батарею, сеть Android и журнал команд. Уведомления остаются в этом окне.");
            if !(1..=20).contains(&selected.len()) {
                ui.weak("В разделе «Телефоны» выберите от 1 до 20 готовых телефонов.");
            }
            ui.horizontal_wrapped(|ui| {
                ui.label("Минимальный заряд");
                ui.add(egui::DragValue::new(&mut self.min).range(0..=100).suffix("%"));
                ui.label("Перегрев от");
                ui.add(egui::DragValue::new(&mut self.max).range(30..=65).suffix(" °C"));
                ui.label("Проверять каждые");
                ui.add(egui::DragValue::new(&mut self.interval).range(5..=120).suffix(" с"));
            });
            if (self.min, self.max, self.interval) != (config.min_battery, config.max_temperature, config.poll_seconds) {
                self.confirmed = None;
                return;
            }
            if self.confirmed.is_some() {
                ui.label("До остановки состав не меняется. После переподключения DroidHub найдёт телефон по уникальному серийному номеру.");
                for serial in &config.devices {
                    ui.label(format!("{} · {serial}", name(serial)));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.add(super::chrome::primary("Начать наблюдение")).clicked() {
                        self.confirmed = None;
                        self.active = Some(Active::start(ui.ctx().clone(), config, selected.clone()));
                    }
                    if ui.button("Отмена").clicked() { self.confirmed = None; }
                });
            } else if ui.add_enabled((1..=20).contains(&selected.len()), egui::Button::new(format!("Проверить выбор · {}", selected.len()))).clicked() {
                self.confirmed = Some((config, selected.clone()));
            }
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn history_only_tracks_changes_and_is_bounded() {
        let mut s = Readings::default();
        let now = SystemTime::now();
        let bad = json!({"devices":[{"issues":["BATTERY_LOW"]}]});
        let good = json!({"devices":[{"issues":[]}]});
        s.apply(good.clone(), now);
        assert!(s.changed.is_empty());
        s.apply(bad.clone(), now);
        s.apply(bad.clone(), now);
        assert_eq!(s.changed.len(), 1);
        assert!(s.badge(now, 30).contains("1 из 1"));
        assert!(s
            .badge(now + Duration::from_secs(90), 30)
            .contains("устарели"));
        for _ in 0..60 {
            s.apply(good.clone(), now);
            s.apply(bad.clone(), now)
        }
        assert_eq!(s.changed.len(), 100);
        assert_eq!(issues(&s.changed[1].2), "В норме");
    }
}
