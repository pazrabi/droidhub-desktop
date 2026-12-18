use eframe::egui;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};
use url::Url;
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, &'static str>;
const LINKS: &str = "Не удалось проверить связи USB. Проверьте файл связей.";
#[cfg(test)]
use droidhub_core::hub_client::parse;
pub(super) use droidhub_core::hub_client::{agent, endpoint};
use droidhub_core::hub_client::{fetch, valid, Row, LIMIT};
fn link_path(dir: &Path, url: &Url) -> PathBuf {
    let key = format!(
        "{}://{}:{}{}",
        url.scheme(),
        url.host_str().unwrap(),
        url.port_or_known_default().unwrap(),
        url.path()
    );
    dir.join(format!("links_{:x}.json", Sha256::digest(key)))
}
pub(super) type Links = BTreeMap<String, String>;
pub(super) fn load(path: &Path) -> Result<Links> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Links::new()),
        Err(_) => return Err(LINKS),
    };
    let mut bytes = vec![];
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| LINKS)?;
    if bytes.len() > LIMIT as usize {
        return Err(LINKS);
    }
    let root: Value = serde_json::from_slice(&bytes).map_err(|_| LINKS)?;
    let rows = root["links"].as_array().ok_or(LINKS)?;
    if root["version"] != 1 || root.as_object().is_none_or(|o| o.len() != 2) || rows.len() > 1000 {
        return Err(LINKS);
    }
    let mut links = Links::new();
    let mut serials = BTreeSet::new();
    for r in rows {
        let id = r["hub_id"].as_str().filter(|v| valid(v)).ok_or(LINKS)?;
        let serial = r["serial"].as_str().filter(|v| valid(v)).ok_or(LINKS)?;
        if r.as_object().is_none_or(|o| o.len() != 2)
            || !serials.insert(serial)
            || links.insert(id.into(), serial.into()).is_some()
        {
            return Err(LINKS);
        }
    }
    Ok(links)
}
fn change(path: &Path, links: &mut Links, id: &str, serial: Option<&str>) -> Result<()> {
    let dir = path.parent().ok_or(LINKS)?;
    fs::create_dir_all(dir).map_err(|_| LINKS)?;
    let lock = fs::File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path.with_extension("json.lock"))
        .map_err(|_| LINKS)?;
    lock.try_lock().map_err(|_| "Файл занят")?;
    if &load(path)? != links {
        return Err("Связи изменились. Обновите список Hub.");
    }
    let mut next = links.clone();
    if let Some(s) = serial {
        if !valid(s)
            || !valid(id)
            || next.len() >= 1000
            || next.contains_key(id)
            || next.values().any(|v| v == s)
        {
            return Err("Проверьте идентификаторы и существующие связи");
        }
        next.insert(id.into(), s.into());
    } else if next.remove(id).is_none() {
        return Err("Связь не найдена");
    }
    let rows: Vec<_> = next
        .iter()
        .map(|(i, s)| json!({"serial":s,"hub_id":i}))
        .collect();
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| LINKS)?;
    tmp.write_all(json!({"version":1,"links":rows}).to_string().as_bytes())
        .map_err(|_| LINKS)?;
    tmp.as_file().sync_all().map_err(|_| LINKS)?;
    tmp.persist(path).map_err(|_| LINKS)?;
    *links = next;
    Ok(())
}
#[path = "link_panel.rs"]
mod link_panel;
#[derive(Default)]
pub struct Hub {
    panel: link_panel::Panel,
    bridge: super::presence::Bridge,
    startup: super::startup::Startup,
    address: String,
    token: Zeroizing<String>,
    search: String,
    rows: Vec<Row>,
    pending: Option<mpsc::Receiver<Result<Vec<Row>>>>,
    links: Links,
    path: Option<PathBuf>,
    last: Option<Instant>,
    error: Option<&'static str>,
    confirm: Option<String>,
    auto: bool,
}
impl Hub {
    pub fn tick(&mut self, ctx: &egui::Context, visible: bool) {
        if !visible {
            self.bridge.leave_screen();
        }
        if let Some((address, token)) = self.startup.poll(ctx) {
            if let Ok(url) = endpoint(&address) {
                self.clear();
                self.address = address;
                self.token = token;
                self.refresh(url, ctx.clone());
            }
        }
        if let Some(rx) = &self.pending {
            let reply = match rx.try_recv() {
                Ok(r) => Some(r),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("Запрос прерван")),
                Err(_) => None,
            };
            if let Some(r) = reply {
                self.pending = None;
                match r {
                    Ok(rows) => {
                        self.rows = rows;
                        self.last = Some(Instant::now());
                        self.error = None;
                        self.path = None;
                        self.links.clear();
                        let url = endpoint(&self.address).unwrap();
                        if url.scheme() == "https" {
                            let path = link_path(&super::history::storage_dir(), &url);
                            match load(&path) {
                                Ok(map) => {
                                    self.path = Some(path);
                                    self.links = map
                                }
                                Err(e) => {
                                    self.bridge.stop();
                                    self.error = Some(e)
                                }
                            }
                        }
                    }
                    Err(e) => {
                        self.clear();
                        self.error = Some(e)
                    }
                }
            }
        }
    }
    fn clear(&mut self) {
        self.leave_links();
        self.bridge.stop();
        self.rows.clear();
        self.pending = None;
        self.path = None;
        self.links.clear();
        self.last = None;
        self.confirm = None;
        self.error = None;
        self.auto = false;
    }
    fn refresh(&mut self, url: Url, ctx: egui::Context) {
        let token = self.token.clone();
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.confirm = None;
        std::thread::spawn(move || {
            let _ = tx.send(fetch(&url, &token));
            ctx.request_repaint();
        });
    }
    pub fn show(&mut self, ui: &mut egui::Ui, selected: &BTreeMap<String, String>) {
        if self.startup.controls(
            ui,
            &self.address,
            &self.token,
            self.last.is_some() && self.pending.is_none() && self.path.is_some(),
        ) {
            return;
        }
        ui.label("Адрес Hub");
        if ui.text_edit_singleline(&mut self.address).changed() {
            self.clear();
            self.token = Default::default();
        }
        ui.label("Токен Hub · сохраняется только по кнопке автоподключения");
        if ui
            .add(egui::TextEdit::singleline(&mut *self.token).password(true))
            .changed()
        {
            self.clear()
        }
        ui.horizontal_wrapped(|ui| {
            let clicked = ui
                .add_enabled(
                    self.pending.is_none(),
                    egui::Button::new("Подключить и обновить"),
                )
                .clicked();
            if ui.button("Отключить").clicked() {
                self.clear();
                self.token = Default::default();
            }
            ui.checkbox(&mut self.auto, "Обновлять каждые 30 с на этой вкладке");
            if self.pending.is_some() {
                ui.spinner();
            } else if clicked || self.auto && self.last.is_some_and(|t| t.elapsed().as_secs() >= 30)
            {
                match endpoint(&self.address) {
                    Ok(url) => self.refresh(url, ui.ctx().clone()),
                    Err(e) => self.error = Some(e),
                }
            }
        });
        if let Some(path) = &self.path {
            if let Ok(url) = endpoint(&self.address) {
                self.bridge
                    .show(ui, &url, path, &self.token, &self.links, selected);
            }
        }
        if let Some(e) = self.error {
            ui.colored_label(crate::chrome::colors().error, e);
        }
        let Some(last) = self.last else { return };
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        ui.label(format!(
            "На сервере {} · онлайн {} · обновлено {} с назад",
            self.rows.len(),
            self.rows.iter().filter(|r| r.online).count(),
            last.elapsed().as_secs()
        ));
        ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Имя, ID или USB"));
        ui.weak("Для связи выберите один телефон в Парке. Связи сохраняются локально для HTTPS.");
        let query = self.search.trim().to_lowercase();
        let mut action = None;
        egui::ScrollArea::both().show(ui, |ui| {
            egui::Grid::new("hub-table").striped(true).show(ui, |ui| {
                for title in [
                    "Имя и ID",
                    "Статус",
                    "Заряд",
                    "Температура",
                    "Экран",
                    "Маршрут",
                    "USB",
                ] {
                    ui.strong(title);
                }
                ui.end_row();
                for r in &self.rows {
                    let linked = self.links.get(&r.id);
                    if ![&r.name, &r.id, linked.unwrap_or(&r.id)]
                        .iter()
                        .any(|s| s.to_lowercase().contains(&query))
                    {
                        continue;
                    }
                    ui.vertical(|ui| {
                        ui.label(&r.name);
                        ui.small(&r.id);
                    });
                    ui.label(if r.online {
                        "Онлайн"
                    } else {
                        "Офлайн"
                    });
                    ui.label(&r.battery);
                    ui.label(&r.temp);
                    ui.label(r.screen);
                    ui.label(r.route);
                    ui.add_enabled_ui(self.pending.is_none() && self.path.is_some(), |ui| {
                        if let Some(s) = linked {
                            ui.label(s);
                            if self.confirm.as_ref() == Some(&r.id) {
                                if ui.button("Подтвердить отвязку").clicked() {
                                    action = Some((r.id.clone(), None))
                                }
                                if ui.button("Отмена").clicked() {
                                    self.confirm = None
                                }
                            } else if ui.small_button("Отвязать").clicked() {
                                self.confirm = Some(r.id.clone())
                            }
                        } else if selected.len() == 1 {
                            let s = selected.keys().next().unwrap();
                            if ui.button(format!("Связать с {s}")).clicked() {
                                action = Some((r.id.clone(), Some(s.clone())))
                            }
                        } else {
                            ui.label("—");
                        }
                    });
                    ui.end_row();
                }
            });
        });
        if let (Some(path), Some((id, serial))) = (&self.path, action) {
            self.error = change(path, &mut self.links, &id, serial.as_deref()).err();
            self.confirm = None;
        }
    }
}

impl Hub {
    pub(super) fn card_status(&self, serial: &str) -> &'static str {
        let Some(last) = self.last else {
            return "Недоступен";
        };
        let Some((id, _)) = self.links.iter().find(|(_, s)| s.as_str() == serial) else {
            return if self.path.is_some() {
                "Не привязан"
            } else {
                "Недоступен"
            };
        };
        if last.elapsed() >= Duration::from_secs(60) {
            return "Привязан · старые данные";
        }
        match self.rows.iter().find(|r| &r.id == id) {
            Some(r) if r.online => "Привязан · онлайн",
            Some(_) => "Привязан · офлайн",
            None => "Привязан · нет в инвентаре",
        }
    }
}

pub(super) struct Inventory<'a> {
    merged: BTreeMap<&'a str, &'a Row>,
    extra: Vec<(&'a Row, Option<&'a str>)>,
    stale: bool,
}
impl Hub {
    pub(super) fn inventory<'a>(&self, usb: impl IntoIterator<Item = &'a Value>) -> Inventory<'_> {
        let mut unique = BTreeMap::new();
        for row in usb {
            if let Some(serial) = row["serial"].as_str() {
                let eligible = row["status"] != "conflict"
                    && !serial.contains(':')
                    && !serial.to_ascii_lowercase().starts_with("emulator-");
                unique
                    .entry(serial)
                    .and_modify(|v| *v = false)
                    .or_insert(eligible);
            }
        }
        let mut merged = BTreeMap::new();
        let mut extra = vec![];
        for row in &self.rows {
            let serial = self.links.get(&row.id).map(String::as_str);
            if let Some(s) = serial.filter(|s| unique.get(s) == Some(&true)) {
                merged.insert(s, row);
            } else {
                extra.push((row, serial));
            }
        }
        Inventory {
            merged,
            extra,
            stale: self
                .last
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(60)),
        }
    }
}
impl Inventory<'_> {
    pub(super) fn has_extra(&self) -> bool {
        !self.extra.is_empty()
    }
    pub(super) fn matches(&self, serial: &str, query: &str) -> bool {
        self.merged.get(serial).is_some_and(|r| {
            r.name.to_lowercase().contains(query) || r.id.to_lowercase().contains(query)
        })
    }
    fn state(&self, r: &Row) -> &'static str {
        if self.stale {
            "старые данные"
        } else if r.online {
            "онлайн"
        } else {
            "офлайн"
        }
    }
    pub(super) fn charge(&self, serial: &str) -> Option<(&str, bool)> {
        self.merged
            .get(serial)
            .map(|row| (row.battery.as_str(), self.stale || !row.online))
    }
    pub(super) fn linked(&self, ui: &mut egui::Ui, serial: &str) {
        if let Some(r) = self.merged.get(serial) {
            let fg = if r.online && !self.stale {
                crate::chrome::colors().accent
            } else {
                crate::chrome::colors().muted
            };
            crate::chrome::pill(
                ui,
                "Hub",
                fg,
                crate::chrome::colors().control,
                crate::chrome::colors().line,
            )
            .on_hover_text(format!(
                "{} · {} · {} · {}",
                r.name,
                self.state(r),
                r.battery,
                r.id
            ));
        }
    }
    pub(super) fn extra_counts(&self) -> (usize, usize) {
        (
            self.extra.len(),
            self.extra
                .iter()
                .filter(|(row, _)| self.stale || !row.online)
                .count(),
        )
    }
    pub(super) fn show_extra(
        &self,
        ui: &mut egui::Ui,
        org: &super::organizer::Organizer,
        query: &str,
        attention: bool,
    ) -> usize {
        let mut shown = 0;
        for &(row, serial) in &self.extra {
            if attention && !self.stale && row.online {
                continue;
            }
            let s = serial.unwrap_or_default();
            if !org.matches(s) {
                continue;
            }
            let alias = org.alias(s);
            if ![s, &row.name, &row.id, &alias]
                .iter()
                .any(|text| text.to_lowercase().contains(query))
            {
                continue;
            }
            if shown == 0 {
                ui.separator();
                ui.strong("Hub · без подтверждённой связи с USB");
            }
            shown += 1;
            let name = if alias.is_empty() { &row.name } else { &alias };
            ui.horizontal_wrapped(|ui| {
                ui.strong(name);
                ui.label(format!(
                    "{} · заряд {} · {}",
                    self.state(row),
                    row.battery,
                    row.temp
                ));
            });
            ui.weak(format!(
                "Hub {} · USB {}",
                row.id,
                serial.unwrap_or("не привязан")
            ));
        }
        shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalizes_api_and_isolates_servers() {
        let path = Path::new("tmp");
        let a = endpoint("https://EXAMPLE.org/base/api/").unwrap();
        assert_eq!(a.as_str(), "https://example.org/base/api/devices");
        assert_eq!(
            link_path(path, &a),
            link_path(
                path,
                &endpoint("https://example.org:443/base/api/devices").unwrap()
            )
        );
        for url in [
            "https://example.org:8443/base",
            "https://example.org/other",
            "https://another.org/base",
        ] {
            assert_ne!(
                link_path(path, &a),
                link_path(path, &endpoint(url).unwrap())
            );
        }
        for url in [
            "http://example.org",
            "https://user@host",
            "https://name:secret@host",
            "https://host:0",
            "https://host/path?x",
            "https://host/#x",
            "file:///tmp",
            "https://",
            "https://host:",
            "https://host\nfoo",
        ] {
            assert!(endpoint(url).is_err())
        }
    }
    #[test]
    fn park_merges_only_explicit_unambiguous_links() {
        let mut hub = Hub {
            rows: parse(br#"[{"id":"a","name":"One"},{"id":"b","name":"Two"},{"id":"same"}]"#)
                .unwrap(),
            links: Links::from([("a".into(), "usb1".into()), ("b".into(), "usb2".into())]),
            last: Some(Instant::now()),
            ..Default::default()
        };
        let usb = vec![
            json!({"serial":"usb1","status":"ready"}),
            json!({"serial":"usb2","status":"conflict"}),
            json!({"serial":"same","status":"ready"}),
        ];
        let inv = hub.inventory(&usb);
        assert!(inv.matches("usb1", "one"));
        assert!(!inv.matches("same", "same"));
        assert_eq!(inv.extra.len(), 2);
        assert!(!inv.stale);
        hub.last = Instant::now().checked_sub(Duration::from_secs(61));
        assert!(hub.inventory(&usb).stale);
        assert_eq!(hub.inventory(&[]).extra.len(), 3);
        assert_eq!(
            hub.inventory(&[usb[0].clone(), usb[0].clone()]).extra.len(),
            3
        );
        hub.clear();
        assert!(!hub.inventory(&usb).has_extra());
    }
    #[test]
    fn fields_and_bad_results() {
        let rows=parse(br#"[{"id":"a","name":"One","transport":"usb","temperature":"31.24","battery":"55","screen_on":true,"note":"hidden"}]"#).unwrap();
        assert_eq!(rows[0].battery, "55%");
        assert_eq!(rows[0].temp, "31.2 °C");
        assert!(rows[0].online);
        assert!(!format!("{rows:?}").contains("hidden"));
        for bad in [
            "{}",
            "[{}]",
            "[null]",
            r#"[{"id":"a"},{"id":"a"}]"#,
            r#"[{"id":" " }]"#,
        ] {
            assert!(parse(bad.as_bytes()).is_err())
        }
        assert!(parse(&vec![b' '; LIMIT as usize + 1]).is_err());
    }
    #[test]
    fn links_roundtrip_conflict_and_corrupt_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("links.json");
        let mut map = load(&path).unwrap();
        change(&path, &mut map, "a", Some("usb")).unwrap();
        assert_eq!(map, load(&path).unwrap());
        assert!(change(&path, &mut map, "b", Some("usb")).is_err());
        assert!(change(&path, &mut map, "a", Some("other")).is_err());
        assert!(change(&path, &mut Links::new(), "b", Some("other")).is_err());
        change(&path, &mut map, "a", None).unwrap();
        assert!(load(&path).unwrap().is_empty());
        fs::write(&path, "bad").unwrap();
        assert!(change(&path, &mut map, "a", Some("usb")).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"bad");
    }
    fn serve(status: &'static str, body: &'static str) -> Result<Vec<Row>> {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = endpoint(&format!("http://{}/base", l.local_addr().unwrap())).unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut data = Vec::new();
            while !data.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                s.read_exact(&mut b).unwrap();
                data.push(b[0]);
                assert!(data.len() < 8192)
            }
            let text = String::from_utf8(data).unwrap();
            assert!(text.starts_with("GET /base/api/devices HTTP/1.1"));
            assert!(text
                .to_lowercase()
                .contains("authorization: bearer fixture"));
            write!(s,"HTTP/1.1 {status}\r\nLocation: /wrong\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        });
        let result = fetch(&url, "fixture");
        server.join().unwrap();
        result
    }
    #[test]
    fn local_inventory() {
        assert_eq!(
            serve("200 OK", r#"[{"id":"device"}]"#).unwrap()[0].id,
            "device"
        );
    }
    #[test]
    fn denies_redirect_and_hides_error_body() {
        assert!(serve("302 Found", "private")
            .unwrap_err()
            .contains("Перенаправление"));
        assert_eq!(
            serve("401 Unauthorized", "private").unwrap_err(),
            "Hub отклонил токен"
        );
    }
    #[test]
    fn disconnect_discards_old_result() {
        let (tx, rx) = mpsc::channel();
        let mut hub = Hub {
            pending: Some(rx),
            auto: true,
            last: Some(Instant::now()),
            ..Default::default()
        };
        hub.clear();
        assert!(tx.send(Ok(vec![])).is_err());
        assert!(hub.last.is_none() && !hub.auto);
    }
}

#[test]
fn attention_counts_stale_and_offline_hub_devices_without_double_counting_usb() {
    let mut hub = Hub {
        rows: parse(
            br#"[{"id":"linked"},{"id":"live","online":true},{"id":"offline","online":false}]"#,
        )
        .unwrap(),
        last: Some(Instant::now()),
        ..Default::default()
    };
    hub.links.insert("linked".into(), "A".into());
    let usb = [json!({"serial":"A","status":"ready"})];
    assert_eq!(hub.inventory(&usb).extra_counts(), (2, 1));
    assert_eq!(hub.inventory(&[]).extra_counts(), (3, 2));
    hub.last = None;
    assert_eq!(hub.inventory(&usb).extra_counts(), (2, 2));
}
