//! Стендовый бенчмарк «Парка» без Python, ADB, Hub и сетевых запросов.
//!
//! Замеры выполняются в headless-режиме: `egui::Context::run` с
//! `RawInput.screen_rect` 1080×700, реальный `Park::content` в `CentralPanel`
//! и `Context::tessellate` без GPU. Синтетические строки записываются в `Park`
//! напрямую; `App::update`, `Park::poll` и `Park::refresh` не вызываются,
//! файлы не читаются и не пишутся.
//!
//! Единственный ввод-вывод `Park::default()` — `tools::Tools::default`: он
//! читает переменные окружения `DROIDHUB_ADB_PATH`, `DROIDHUB_SCRCPY_PATH`,
//! `PATH`, `ANDROID_HOME` и проверяет наличие `adb`/`scrcpy` через
//! `Path::is_file`. Это только чтение метаданных файловой системы, без записи
//! и без доступа к данным пользователя. `organizer::Organizer::new(None)`
//! файл не читает (путь отсутствует), остальные поля `Park` используют
//! производный `Default`.

use super::{card, organizer, Park};
use eframe::egui;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Instant;

/// Размеры синтетического парка, для которых строится отчёт.
const COUNTS: [usize; 5] = [2, 5, 10, 20, 50];
const SCREEN_WIDTH: f32 = 1080.0;
const SCREEN_HEIGHT: f32 = 700.0;
const FULL_WARMUP: usize = 5;
const FULL_REPEATS: usize = 30;
const QUICK_WARMUP: usize = 1;
const QUICK_REPEATS: usize = 5;

const MODELS: [&str; 6] = [
    "Pixel 7",
    "Redmi Note 11",
    "Realme C30s",
    "Samsung Galaxy A53",
    "Xiaomi 13",
    "Motorola Edge 40",
];

/// Запускает полный стендовый набор и возвращает JSON-отчёт.
///
/// `quick` включает сокращённый профиль: прогрев 1 и 5 замеров вместо 5 и 30.
pub(super) fn run(quick: bool) -> Value {
    let (warmup, repeats) = if quick {
        (QUICK_WARMUP, QUICK_REPEATS)
    } else {
        (FULL_WARMUP, FULL_REPEATS)
    };
    let mut results = Vec::with_capacity(COUNTS.len());
    for count in COUNTS {
        results.push(run_count(count, warmup, repeats));
    }
    json!({
        "synthetic": true,
        "backend": "egui-headless",
        "quick": quick,
        "counts": COUNTS,
        "warmup": warmup,
        "repeats": repeats,
        "unit": "ms",
        "screen": {
            "width": SCREEN_WIDTH,
            "height": SCREEN_HEIGHT,
        },
        "method": "egui::Context::run (headless, 1080x700) + CentralPanel с Park::content + Context::tessellate; \
                   миллисекунды включают построение кадра и тесселяцию, без GPU, ADB, Hub и сети",
        "results": results,
    })
}

/// Считает один размер парка: подготавливает `Park` и прогоняет все операции.
fn run_count(count: usize, warmup: usize, repeats: usize) -> Value {
    let ctx = headless_context();
    let base = synthetic_rows(count, 0);
    let mut park = park_with(base.clone());

    // 1. Нормальный список: новый снимок устройств целиком.
    let render_update = benchmark(&mut park, &ctx, warmup, repeats, |park, ctx, index| {
        let mut fresh = Some(synthetic_rows(count, index as u64 + 1));
        timed_frame(
            park,
            ctx,
            move |park| {
                if let Some(rows) = fresh.take() {
                    park.rows = rows;
                }
            },
            |_, _| {},
        )
    });

    // 2. Обновление состояний: часть строк переходит в offline/ready.
    let state_update = benchmark(&mut park, &ctx, warmup, repeats, |park, ctx, index| {
        let mut fresh = Some(synthetic_state_rows(count, index as u64 + 1));
        timed_frame(
            park,
            ctx,
            move |park| {
                if let Some(rows) = fresh.take() {
                    park.rows = rows;
                }
            },
            |_, _| {},
        )
    });

    // 3. Фильтр: программно выставленный поисковый запрос.
    park.rows = base.clone();
    park.selected.clear();
    let query = base[0]["model"].as_str().unwrap_or_default().to_owned();
    let filter = benchmark(&mut park, &ctx, warmup, repeats, |park, ctx, index| {
        let mut next = Some(if index % 2 == 0 {
            query.clone()
        } else {
            String::new()
        });
        timed_frame(
            park,
            ctx,
            move |park| {
                if let Some(text) = next.take() {
                    park.search = text;
                }
            },
            |_, _| {},
        )
    });
    park.search.clear();

    // 4. Выбор: программно выставленная выбранная строка.
    park.rows = base.clone();
    park.search.clear();
    let targets: Vec<(String, String)> = base
        .iter()
        .filter_map(|row| {
            Some((
                row["serial"].as_str()?.to_owned(),
                row["transport"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let select = benchmark(&mut park, &ctx, warmup, repeats, |park, ctx, index| {
        let (serial, transport) = &targets[index % targets.len()];
        let mut next = Some(BTreeMap::from([(serial.clone(), transport.clone())]));
        timed_frame(
            park,
            ctx,
            move |park| {
                if let Some(selection) = next.take() {
                    park.selected = selection;
                }
            },
            |_, _| {},
        )
    });
    park.selected.clear();

    // 5. Открытие карточки: Card::new и show внутри того же кадра.
    park.rows = base.clone();
    let row = base[0].clone();
    let card_open = benchmark(&mut park, &ctx, warmup, repeats, |park, ctx, _index| {
        let row = row.clone();
        timed_frame(
            park,
            ctx,
            |_| {},
            move |ctx, park| {
                let mut card = card::Card::new(&row);
                let _ = card.show(ctx, park, false);
            },
        )
    });

    json!({
        "phones": count,
        "operations": {
            "render_update": render_update,
            "state_update": state_update,
            "filter": filter,
            "select": select,
            "card_open": card_open,
        },
    })
}

/// Готовит `Park` для стенда: демо-режим, синтетические строки, организатор
/// в памяти и отметка обновления. Сетевые поля остаются производными.
fn park_with(rows: Vec<Value>) -> Park {
    Park {
        demo: true,
        rows,
        organizer: Some(organizer::Organizer::new(None)),
        updated: Some(Instant::now()),
        page: 0,
        ..Default::default()
    }
}

/// Headless-контекст с теми же визуальными настройками, что и в `main`.
fn headless_context() -> egui::Context {
    let ctx = egui::Context::default();
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = egui::Color32::from_rgb(24, 28, 36);
    visuals.selection.bg_fill = egui::Color32::from_rgb(33, 82, 111);
    visuals.widgets.noninteractive.fg_stroke.color = egui::Color32::from_rgb(223, 230, 240);
    ctx.set_visuals(visuals);
    ctx.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(9., 7.);
        style.spacing.button_padding = egui::vec2(10., 6.);
        style.spacing.interact_size.y = 28.;
        style
            .text_styles
            .insert(egui::TextStyle::Body, egui::FontId::proportional(15.));
        style
            .text_styles
            .insert(egui::TextStyle::Button, egui::FontId::proportional(15.));
    });
    ctx
}

fn frame_input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(SCREEN_WIDTH, SCREEN_HEIGHT),
        )),
        ..Default::default()
    }
}

/// Один кадр: программное изменение состояния, `Park::content` в
/// `CentralPanel`, необязательный оверлей (карточка), затем тесселяция.
///
/// Возвращает `(построение, tessellate)` в миллисекундах.
fn timed_frame(
    park: &mut Park,
    ctx: &egui::Context,
    mut mutate: impl FnMut(&mut Park),
    mut after: impl FnMut(&egui::Context, &mut Park),
) -> (f64, f64) {
    let input = frame_input();
    let start = Instant::now();
    let output = ctx.run(input, |ctx| {
        mutate(park);
        egui::CentralPanel::default().show(ctx, |ui| park.content(ui, "Парк", false));
        after(ctx, park);
    });
    let built = Instant::now();
    let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
    let tessellated = Instant::now();
    std::hint::black_box(&primitives);
    (elapsed_ms(start, built), elapsed_ms(built, tessellated))
}

fn elapsed_ms(from: Instant, to: Instant) -> f64 {
    to.saturating_duration_since(from).as_secs_f64() * 1000.0
}

/// Выполняет прогрев и замеры одной операции.
fn benchmark(
    park: &mut Park,
    ctx: &egui::Context,
    warmup: usize,
    repeats: usize,
    mut step: impl FnMut(&mut Park, &egui::Context, usize) -> (f64, f64),
) -> Value {
    for index in 0..warmup {
        step(park, ctx, index);
    }
    let mut build = Vec::with_capacity(repeats);
    let mut tessellate = Vec::with_capacity(repeats);
    let mut total = Vec::with_capacity(repeats);
    for index in 0..repeats {
        let (built, tessellated) = step(park, ctx, warmup + index);
        build.push(built);
        tessellate.push(tessellated);
        total.push(built + tessellated);
    }
    operation_json(&build, &tessellate, &total)
}

fn operation_json(build: &[f64], tessellate: &[f64], total: &[f64]) -> Value {
    let mut value = Summary::from_samples(total).to_json();
    if let Value::Object(map) = &mut value {
        map.insert("unit".to_owned(), Value::String("ms".to_owned()));
        map.insert("build".to_owned(), Summary::from_samples(build).to_json());
        map.insert(
            "tessellate".to_owned(),
            Summary::from_samples(tessellate).to_json(),
        );
    }
    value
}

/// Генерирует синтетические строки в формате, который ожидает `Park::content`.
///
/// `serial` и `transport` уникальны, `serial` не содержит `:` и не начинается
/// с `emulator-`, поэтому карточка для таких строк доступна.
fn synthetic_rows(count: usize, seed: u64) -> Vec<Value> {
    build_rows(count, seed, false)
}

/// Вариант для замера обновления состояний: часть строк становится offline.
fn synthetic_state_rows(count: usize, seed: u64) -> Vec<Value> {
    build_rows(count, seed, true)
}

fn build_rows(count: usize, seed: u64, mixed: bool) -> Vec<Value> {
    (0..count)
        .map(|i| {
            let idx = i + 1;
            let offline = mixed && (i as u64 + seed).is_multiple_of(3);
            let status = if offline { "offline" } else { "ready" };
            let state = if offline { "disconnected" } else { "connected" };
            json!({
                "serial": format!("BENCH-{count:02}-{idx:03}"),
                "transport": format!("transport-{count:02}-{idx:03}"),
                "model": MODELS[i % MODELS.len()],
                "state": state,
                "usb": format!("{}-{}", 1 + (i as u64 + seed) % 2, idx),
                "status": status,
            })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Summary {
    count: usize,
    min: f64,
    median: f64,
    mean: f64,
    p95: f64,
    max: f64,
}

impl Summary {
    fn from_samples(samples: &[f64]) -> Self {
        if samples.is_empty() {
            return Self {
                count: 0,
                min: 0.0,
                median: 0.0,
                mean: 0.0,
                p95: 0.0,
                max: 0.0,
            };
        }
        let mut sorted = samples.to_vec();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let count = sorted.len();
        let mean = sorted.iter().sum::<f64>() / count as f64;
        Self {
            count,
            min: round3(sorted[0]),
            median: round3(percentile(&sorted, 50.0)),
            mean: round3(mean),
            p95: round3(percentile(&sorted, 95.0)),
            max: round3(sorted[count - 1]),
        }
    }

    fn to_json(self) -> Value {
        json!({
            "count": self.count,
            "min": self.min,
            "median": self.median,
            "mean": self.mean,
            "p95": self.p95,
            "max": self.max,
        })
    }
}

/// Процентиль методом линейной интерполяции (как в Python-скрипте).
fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let rank = (p / 100.0) * (sorted.len() - 1) as f64;
    let low = rank.floor() as usize;
    let high = (low + 1).min(sorted.len() - 1);
    let weight = rank - low as f64;
    sorted[low] * (1.0 - weight) + sorted[high] * weight
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(left: f64, right: f64) {
        assert!((left - right).abs() < 1e-9, "{left} != {right}");
    }

    #[test]
    fn percentile_uses_linear_interpolation() {
        let sorted = [0.0, 10.0, 20.0, 30.0];
        close(percentile(&sorted, 0.0), 0.0);
        close(percentile(&sorted, 50.0), 15.0);
        close(percentile(&sorted, 95.0), 28.5);
        close(percentile(&sorted, 100.0), 30.0);
    }

    #[test]
    fn summary_reports_all_required_fields() {
        let summary = Summary::from_samples(&[30.0, 10.0, 20.0, 0.0]);
        assert_eq!(summary.count, 4);
        close(summary.min, 0.0);
        close(summary.median, 15.0);
        close(summary.mean, 15.0);
        close(summary.p95, 28.5);
        close(summary.max, 30.0);
        let value = summary.to_json();
        for key in ["count", "min", "median", "mean", "p95", "max"] {
            assert!(value.get(key).is_some(), "нет поля {key}");
        }
    }

    #[test]
    fn summary_handles_empty_and_single_samples() {
        let empty = Summary::from_samples(&[]);
        assert_eq!(empty.count, 0);
        close(empty.min, 0.0);
        close(empty.median, 0.0);
        close(empty.p95, 0.0);
        close(empty.max, 0.0);

        let single = Summary::from_samples(&[2.5]);
        assert_eq!(single.count, 1);
        close(single.min, 2.5);
        close(single.median, 2.5);
        close(single.mean, 2.5);
        close(single.p95, 2.5);
        close(single.max, 2.5);
    }

    #[test]
    fn summary_rounds_to_three_decimals() {
        let summary = Summary::from_samples(&[1.23456]);
        close(summary.min, 1.235);
        close(summary.median, 1.235);
        close(summary.mean, 1.235);
        close(summary.p95, 1.235);
        close(summary.max, 1.235);
    }

    #[test]
    fn synthetic_rows_are_unique_and_ui_compatible() {
        let rows = synthetic_rows(50, 3);
        assert_eq!(rows.len(), 50);
        let mut serials = std::collections::BTreeSet::new();
        let mut transports = std::collections::BTreeSet::new();
        for row in &rows {
            let serial = row["serial"].as_str().expect("serial");
            assert!(!serial.contains(':'));
            assert!(!serial.to_ascii_lowercase().starts_with("emulator-"));
            assert!(serials.insert(serial.to_owned()), "повтор serial");
            assert!(
                transports.insert(row["transport"].as_str().expect("transport").to_owned()),
                "повтор transport"
            );
            assert!(row["model"].as_str().is_some());
            assert!(row["state"].as_str().is_some());
            assert!(row["usb"].as_str().is_some());
            assert!(matches!(row["status"].as_str(), Some("ready" | "offline")));
        }
        let mixed = synthetic_state_rows(50, 2);
        assert!(mixed.iter().any(|row| row["status"] == "offline"));
        assert!(mixed.iter().any(|row| row["status"] == "ready"));
    }

    #[test]
    fn quick_run_reports_full_schema_without_serials() {
        let report = run(true);
        assert_eq!(report["synthetic"], json!(true));
        assert_eq!(report["backend"], json!("egui-headless"));
        assert_eq!(report["quick"], json!(true));
        assert_eq!(report["counts"], json!([2, 5, 10, 20, 50]));
        assert_eq!(report["warmup"], json!(1));
        assert_eq!(report["repeats"], json!(5));
        let results = report["results"].as_array().expect("results");
        assert_eq!(results.len(), COUNTS.len());
        for (block, phones) in results.iter().zip(COUNTS) {
            assert_eq!(block["phones"], json!(phones));
            for name in [
                "render_update",
                "state_update",
                "filter",
                "select",
                "card_open",
            ] {
                let op = &block["operations"][name];
                assert_eq!(op["unit"], json!("ms"), "{name}: единицы");
                assert_eq!(op["count"], json!(5), "{name}: count");
                let min = op["min"].as_f64().expect("min");
                let median = op["median"].as_f64().expect("median");
                let mean = op["mean"].as_f64().expect("mean");
                let p95 = op["p95"].as_f64().expect("p95");
                let max = op["max"].as_f64().expect("max");
                assert!(min <= median && median <= p95 && p95 <= max, "{name}");
                assert!(min <= mean && mean <= max, "{name}");
                assert_eq!(op["build"]["count"], json!(5), "{name}: build");
                assert_eq!(op["tessellate"]["count"], json!(5), "{name}: tessellate");
            }
        }
        let text = serde_json::to_string(&report).expect("json");
        assert!(
            !text.contains("BENCH-"),
            "в отчёт попал синтетический serial"
        );
        assert!(!text.contains("transport-"), "в отчёт попал transport");
    }
}
