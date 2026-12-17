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
    seen: BTreeMap<String, (String, Instant)>,
}

impl Marks {
    pub fn observe(&mut self, rows: &[Value], selected: &mut Targets) {
        for row in rows {
            if let Some(serial) = row["serial"].as_str().filter(|s| pilot_usb::local(s)) {
                if row["status"] == "conflict" {
                    continue;
                }
                let entry = self
                    .seen
                    .entry(serial.into())
                    .or_insert_with(|| (String::new(), Instant::now()));
                if let Some(model) = row["model"].as_str().filter(|m| !m.is_empty()) {
                    entry.0 = model.into();
                }
                entry.1 = Instant::now();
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

    pub fn missing(&self, rows: &[Value]) -> Vec<Value> {
        self.seen.iter().filter(|(s,_)|!rows.iter().any(|r|r["serial"]==s.as_str()))
            .map(|(serial,(model,_))|serde_json::json!({"serial":serial,"model":model,"status":"offline","missing":true})).collect()
    }
    pub fn age(&self, s: &str) -> u64 {
        self.seen.get(s).map_or(0, |(_, t)| t.elapsed().as_secs())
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
