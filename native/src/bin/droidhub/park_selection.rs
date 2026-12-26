use super::{picker, BTreeMap, BTreeSet, Value};
use droidhub_core::pilot_usb;
use std::time::Instant;

type Targets = BTreeMap<String, String>;

// Only visible, live bindings belong in Park.selected. A suspended mark
// requires an explicit user choice even if ADB later reuses a transport ID.
#[derive(Default)]
pub(super) struct Marks {
    hidden: Targets,
    unavailable: BTreeSet<String>,
    hidden_unavailable: BTreeSet<String>,
    seen: BTreeMap<String, (String, String)>,
    battery: BTreeMap<String, (String, u8, Instant, bool)>,
}

impl Marks {
    pub fn observe(&mut self, rows: &[Value], selected: &mut Targets) {
        let time = chrono::Local::now().format("%H:%M:%S").to_string();
        for (s, (tid, _, _, stale)) in &mut self.battery {
            *stale |= !valid(rows, s, tid);
        }
        for row in rows {
            if let Some(serial) = row["serial"].as_str().filter(|s| pilot_usb::local(s)) {
                if row["status"] == "conflict" {
                    continue;
                }
                let entry = self.seen.entry(serial.into()).or_default();
                if let Some(model) = row["model"].as_str().filter(|m| !m.is_empty()) {
                    entry.0 = model.into();
                }
                entry.1.clone_from(&time);
            }
        }
        for bindings in [selected, &mut self.hidden] {
            bindings.retain(|s, t| {
                if !valid(rows, s, t) {
                    self.unavailable.insert(s.clone());
                    return false;
                }
                true
            });
        }
    }

    pub fn include_group(&mut self, serials: impl Iterator<Item = impl AsRef<str>>) {
        for serial in serials {
            let s = serial.as_ref();
            self.seen
                .entry(s.to_owned())
                .or_insert_with(|| (String::new(), "—".into()));
        }
    }
    pub fn model(&self, serial: &str) -> &str {
        self.seen.get(serial).map_or("", |(model, _)| model)
    }
    pub fn missing(&self, rows: &[Value]) -> Vec<Value> {
        let present: BTreeSet<_> = rows.iter().filter_map(|r| r["serial"].as_str()).collect();
        self.seen
            .iter()
            .filter(|(s, _)| !present.contains(s.as_str()))
            .map(|(serial, (model, _))| {
                let title = (!model.is_empty()).then_some(model);
                serde_json::json!({"serial":serial,"model":title,"status":"offline","missing":true})
            })
            .collect()
    }
    pub fn seen_at(&self, s: &str) -> &str {
        self.seen.get(s).map_or("—", |(_, time)| time.as_str())
    }
    pub fn measured(&mut self, serial: &str, tid: &str, level: u8, at: Instant, stale: bool) {
        if level <= 100 {
            self.battery
                .insert(serial.into(), (tid.into(), level, at, stale));
        }
    }
    pub fn charge(&self, serial: &str, tid: &str, hub: Option<(&str, bool)>) -> String {
        match self.charge_value(serial, tid, hub) {
            Some((level, true)) => format!("{level}% (устар.)"),
            Some((level, false)) => format!("{level}%"),
            None => "—".into(),
        }
    }
    pub fn charge_value(
        &self,
        serial: &str,
        tid: &str,
        hub: Option<(&str, bool)>,
    ) -> Option<(u8, bool)> {
        let mut previous = None;
        if let Some((id, level, at, stale)) = self.battery.get(serial) {
            if !stale && id == tid && at.elapsed().as_secs() < 60 {
                return Some((*level, false));
            }
            previous = Some((*level, true));
        }
        if let Some((text, stale)) = hub {
            if let Some(level) = text
                .strip_suffix('%')
                .and_then(|v| v.parse::<u8>().ok())
                .filter(|v| *v <= 100)
            {
                if !stale {
                    return Some((level, false));
                }
                previous.get_or_insert((level, true));
            }
        }
        previous
    }
    pub fn filter(&mut self, selected: &mut Targets, visible: &BTreeSet<String>) {
        for s in selected.keys() {
            self.unavailable.remove(s);
            self.hidden.remove(s);
        }
        selected.append(&mut self.hidden);
        selected.retain(|s, t| {
            if visible.contains(s) {
                return true;
            }
            self.hidden.insert(s.clone(), t.clone());
            false
        });
        self.hidden_unavailable = self.unavailable.difference(visible).cloned().collect();
    }
    pub fn all(&self, selected: &Targets) -> BTreeSet<String> {
        selected
            .keys()
            .chain(self.hidden.keys())
            .chain(&self.unavailable)
            .cloned()
            .collect()
    }
    pub fn visible_count(&self, selected: &Targets) -> usize {
        selected.len() + self.unavailable.len() - self.hidden_unavailable.len()
    }
    pub fn summary(&self, selected: &Targets) -> String {
        format!(
            "Выбрано {} (скрыто {}) · Недоступно {}",
            self.visible_count(selected),
            self.hidden.len() + self.hidden_unavailable.len(),
            self.unavailable.len()
        )
    }
    pub fn has_hidden_or_unavailable(&self) -> bool {
        !self.hidden.is_empty()
            || !self.hidden_unavailable.is_empty()
            || !self.unavailable.is_empty()
    }
    pub fn compact_summary(&self, selected: &Targets) -> String {
        let visible = self.visible_count(selected);
        let hidden = self.hidden.len() + self.hidden_unavailable.len();
        let unavail = self.unavailable.len();
        let mut s = format!("Выбрано: {visible}");
        if hidden > 0 {
            s.push_str(&format!(" · скрыто {hidden}"));
        }
        if unavail > 0 {
            s.push_str(&format!(" · недоступно {unavail}"));
        }
        s
    }
    pub fn checked(&self, s: &str) -> bool {
        self.unavailable.contains(s)
    }
    pub fn mark(&mut self, selected: &mut Targets, s: &str, t: Option<&String>, checked: bool) {
        self.unavailable.remove(s);
        self.hidden_unavailable.remove(s);
        self.hidden.remove(s);
        selected.remove(s);
        if checked {
            if let Some(t) = t {
                selected.insert(s.into(), t.clone());
            } else {
                self.unavailable.insert(s.into());
            }
        }
    }
    pub fn clear(&mut self) {
        self.hidden.clear();
        self.unavailable.clear();
        self.hidden_unavailable.clear();
    }
    pub fn launch(&self, w: &mut picker::Workspace, rows: &[Value], selected: &Targets) {
        w.reset(rows, selected);
        for s in &self.unavailable {
            w.excluded.insert(
                s.clone(),
                match pilot_usb::presence(rows, s) {
                    Some(false) => "Нет связи",
                    Some(true) => "Подключение изменилось. Выберите телефон заново",
                    None => "Телефон не готов к запуску по USB",
                },
            );
        }
        for s in self.hidden.keys().chain(&self.hidden_unavailable) {
            w.excluded.insert(s.clone(), "Скрыто фильтром или поиском");
        }
    }
}

pub(super) fn valid(rows: &[Value], s: &str, t: &str) -> bool {
    pilot_usb::presence(rows, s) == Some(true)
        && rows.iter().any(|r| r["serial"] == s && r["transport"] == t)
        && rows.iter().filter(|r| r["transport"] == t).count() == 1
}

/// Only resolve a serial to a transport when both identify a single ready USB phone.
pub(super) fn transport<'a>(rows: &'a [Value], serial: &str) -> Option<&'a str> {
    let tid = rows
        .iter()
        .find(|row| row["serial"].as_str() == Some(serial))?["transport"]
        .as_str()?;
    valid(rows, serial, tid).then_some(tid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn rows() -> Vec<Value> {
        vec![
            json!({"serial":"A","transport":"7","status":"ready","usb":"1","model":"Alpha"}),
            json!({"serial":"B","transport":"8","status":"ready","usb":"2"}),
        ]
    }
    #[test]
    fn visible_selection_adds_without_launching_hidden() {
        let mut m = Marks::default();
        let mut targets = Targets::from([("A".into(), "7".into())]);
        m.observe(&rows(), &mut targets);
        m.filter(&mut targets, &BTreeSet::from(["B".into()]));
        m.mark(&mut targets, "B", Some(&"8".into()), true);
        assert_eq!(m.summary(&targets), "Выбрано 1 (скрыто 1) · Недоступно 0");
        let mut w = picker::Workspace::default();
        m.launch(&mut w, &rows(), &targets);
        assert_eq!(w.targets, Targets::from([("B".into(), "8".into())]));
        assert_eq!(w.excluded["A"], "Скрыто фильтром или поиском");
        m.filter(&mut targets, &BTreeSet::from(["A".into(), "B".into()]));
        assert_eq!(targets.len(), 2);
    }
    #[test]
    fn lost_while_filtered_cannot_rejoin_even_with_same_transport() {
        let mut m = Marks::default();
        let mut targets = Targets::from([("A".into(), "7".into())]);
        m.observe(&rows(), &mut targets);
        m.filter(&mut targets, &BTreeSet::new());
        m.observe(&[], &mut targets);
        let missing = m.missing(&[]);
        assert_eq!(missing[0]["model"], "Alpha");
        assert!(missing[0].get("transport").is_none());
        m.observe(&rows(), &mut targets);
        assert!(m.missing(&rows()).is_empty());
        m.filter(&mut targets, &BTreeSet::from(["A".into()]));
        assert!(targets.is_empty());
        assert_eq!(m.summary(&targets), "Выбрано 1 (скрыто 0) · Недоступно 1");
        m.clear();
        assert!(m.all(&targets).is_empty());
    }
    #[test]
    fn conflicts_and_changed_transport_are_blocked() {
        let mut m = Marks::default();
        for (field, val) in [("transport", "7"), ("serial", "A")] {
            let mut list = rows();
            list[1][field] = json!(val);
            assert!(!valid(&list, "A", "7"));
        }
        let mut targets = Targets::from([("A".into(), "5".into())]);
        m.observe(&rows(), &mut targets);
        assert!(targets.is_empty());
        assert!(m.checked("A"));
    }
}

#[test]
fn charge_uses_fresh_readings_and_expires_on_loss() {
    let mut m = Marks::default();
    assert_eq!(m.charge("A", "7", None), "—");
    m.measured("A", "7", 85, Instant::now(), false);
    assert_eq!(m.charge("A", "7", Some(("50%", false))), "85%");
    assert_eq!(m.charge("A", "8", None), "85% (устар.)");
    m.observe(&[], &mut Targets::new());
    assert_eq!(m.charge("A", "7", None), "85% (устар.)");
    assert_eq!(m.charge("A", "7", Some(("50%", false))), "50%");
    assert_eq!(m.charge("B", "8", Some(("0%", true))), "0% (устар.)");
    assert_eq!(m.charge("B", "8", Some(("101%", false))), "—");
    m.measured(
        "A",
        "7",
        10,
        Instant::now() - std::time::Duration::from_secs(60),
        false,
    );
    assert_eq!(m.charge("A", "7", None), "10% (устар.)");
}

#[test]
fn last_seen_keeps_local_clock_when_disconnected() {
    let mut m = Marks::default();
    let mut selected = Targets::new();
    m.observe(
        &[serde_json::json!({"serial":"A","status":"ready"})],
        &mut selected,
    );
    let at = m.seen_at("A").to_owned();
    assert!(chrono::NaiveTime::parse_from_str(&at, "%H:%M:%S").is_ok());
    m.observe(&[], &mut selected);
    assert_eq!(m.seen_at("A"), at);
    assert_eq!(m.seen_at("B"), "—");
}
