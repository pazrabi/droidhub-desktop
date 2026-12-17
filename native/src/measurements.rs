//! Rebuild operator-facing summaries from typed measurements. Journal strings
//! such as summary, value, package names and raw device output are untrusted.
use super::{battery_health_label, internet_label, is_android_version, network_label, GIB};
use serde_json::Value;

pub fn describe(step: &Value) -> Option<String> {
    if !matches!(step["status"].as_str(), Some("succeeded" | "failed")) {
        return None;
    }
    let number = |key: &str, max: u64| step[key].as_u64().filter(|v| *v <= max);
    let id = step["id"].as_str()?;
    match id {
        "android_version" => {
            let version = step["version"].as_str()?;
            is_android_version(version).then(|| format!("Android {version}"))
        }
        "boot" => Some(
            if step["completed"].as_bool()? {
                "Android загружен"
            } else {
                "Загрузка не завершена"
            }
            .into(),
        ),
        "battery" => {
            let mut fields = vec![format!("{}%", number("level", 100)?)];
            if let Some(
                h
                @ ("unknown" | "good" | "overheat" | "dead" | "over_voltage" | "failure" | "cold"),
            ) = step["health"].as_str()
            {
                fields.push(battery_health_label(h).into());
            }
            if let Some(temp) = step["temperature_c"]
                .as_f64()
                .filter(|t| (-100.0..=200.0).contains(t))
            {
                fields.push(format!("{temp:.1} °C"));
            }
            if let Some(on) = step["charging"].as_bool() {
                fields.push(
                    if on {
                        "идёт зарядка"
                    } else {
                        "зарядка не идёт"
                    }
                    .into(),
                );
            }
            Some(fields.join(" · "))
        }
        "check_threshold" => Some(format!(
            "Заряд {}%, минимум {}%",
            number("level", 100)?,
            number("minimum", 100)?
        )),
        "storage" | "memory" => {
            let total = number("total_bytes", i64::MAX as u64).filter(|n| *n > 0)?;
            let free = number(
                if id == "storage" {
                    "free_bytes"
                } else {
                    "available_bytes"
                },
                total,
            )?;
            Some(format!(
                "Доступно {:.1} из {:.1} ГиБ",
                free as f64 / GIB,
                total as f64 / GIB
            ))
        }
        "frame" => {
            let w = number("width", 24_000_000)?;
            let h = number("height", 24_000_000)?;
            (1..=24_000_000)
                .contains(&(w * h))
                .then(|| format!("{w} × {h} PNG"))
        }
        "network" => {
            let transport = step["transport"].as_str()?;
            if !matches!(
                transport,
                "NONE" | "WIFI" | "CELLULAR" | "ETHERNET" | "VPN" | "BLUETOOTH"
            ) {
                return None;
            }
            let mut fields = vec![network_label(transport).to_owned()];
            if let Some(label) = step["internet_status"].as_str().and_then(internet_label) {
                fields.push(label.into());
            }
            if let Some(n) = number("dns_count", 256) {
                fields.push(format!("DNS-серверов {n}"));
            }
            for (key, name) in [
                ("vpn", "VPN"),
                ("proxy", "прокси"),
                ("private_dns", "частный DNS"),
            ] {
                if let Some(on) = step[key].as_bool() {
                    fields.push(format!("{name} {}", if on { "вкл." } else { "выкл." }));
                }
            }
            Some(fields.join(" · "))
        }
        "hardware" => {
            let mut labels = vec![];
            for (key, label) in [
                ("camera", "камера"),
                ("microphone", "микрофон"),
                ("speakers", "аудиовыход"),
                ("wifi", "Wi-Fi"),
                ("bluetooth", "Bluetooth"),
                ("touchscreen", "сенсор"),
            ] {
                if step["declared"][key].as_bool()? {
                    labels.push(label);
                }
            }
            Some(if labels.is_empty() {
                "Список возможностей пуст".into()
            } else {
                format!("По данным Android доступны {}", labels.join(", "))
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn reconstructs_only_valid_measurements() {
        let show = |mut v: Value| {
            v["status"] = json!("succeeded");
            v["summary"] = json!("PRIVATE");
            describe(&v)
        };
        for (v, want) in [
            (
                json!({"id":"android_version","version":"14.1"}),
                "Android 14.1",
            ),
            (
                json!({"id":"battery","level":72,"charging":false,"temperature_c":29.4,"health":"good"}),
                "72% · в норме · 29.4 °C · зарядка не идёт",
            ),
            (
                json!({"id":"frame","width":1080,"height":1920}),
                "1080 × 1920 PNG",
            ),
            (
                json!({"id":"storage","total_bytes":2147483648u64,"free_bytes":1073741824}),
                "Доступно 1.0 из 2.0 ГиБ",
            ),
            (
                json!({"id":"memory","total_bytes":1073741824,"available_bytes":0}),
                "Доступно 0.0 из 1.0 ГиБ",
            ),
            (
                json!({"id":"network","transport":"WIFI","dns_count":2,"vpn":false,"proxy":"PRIVATE","internet_status":"PRIVATE"}),
                "Wi-Fi · DNS-серверов 2 · VPN выкл.",
            ),
            (
                json!({"id":"check_threshold","level":14,"minimum":20}),
                "Заряд 14%, минимум 20%",
            ),
            (
                json!({"id":"boot","completed":false}),
                "Загрузка не завершена",
            ),
            (
                json!({"id":"hardware","declared":{"camera":true,"microphone":false,"speakers":false,"wifi":true,"bluetooth":false,"touchscreen":false}}),
                "По данным Android доступны камера, Wi-Fi",
            ),
        ] {
            assert_eq!(show(v).as_deref(), Some(want));
        }
        for v in [
            json!({"id":"battery","level":101}),
            json!({"id":"network","transport":"PRIVATE"}),
            json!({"id":"hardware","declared":{}}),
            json!({"id":"android_version","version":"PRIVATE"}),
            json!({"id":"memory","total_bytes":4,"available_bytes":5}),
            json!({"id":"frame","width":24000000,"height":2}),
        ] {
            assert!(show(v).is_none());
        }
        assert!(describe(&json!({"id":"battery","status":"skipped","level":50})).is_none());
    }
}
