use super::{change, load, Hub, Links, Row, LIMIT, LINKS};
use crate::park_selection::valid;
use eframe::egui;
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

type Pair = (String, String);

#[derive(Default)]
pub(super) struct Panel {
    usb: Option<Pair>,
    remote: Option<String>,
    selected: Option<Pair>,
    removing: bool,
    message: Option<&'static str>,
}

fn candidates(rows: &[Value], links: &Links) -> Vec<(Pair, String)> {
    rows.iter()
        .filter_map(|row| {
            let s = row["serial"].as_str()?;
            let t = row["transport"].as_str()?;
            if !valid(rows, s, t) || links.values().any(|linked| linked == s) {
                return None;
            }
            let model = row["model"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or("USB");
            Some(((s.into(), t.into()), format!("{model} ({s})")))
        })
        .collect()
}

fn summary(local: Option<bool>, remote: Option<bool>, state: &str) -> String {
    match (local,remote) {
        (Some(true),Some(true))=>"Обе стороны подключены и готовы к работе",
        (Some(true),Some(false))=>"Локальное USB-устройство готово, но устройство DroidHub не в сети (офлайн)",
        (Some(false),Some(true))=>return format!("Устройство DroidHub в сети, но локальное USB-устройство не готово ({state})"),
        (Some(false),Some(false))=>"Локальное USB-устройство не готово и устройство DroidHub не в сети (офлайн)",
        (Some(true),None)=>"Локальное USB-устройство готово, но устройство DroidHub отсутствует в списке",
        (Some(false),None)=>return format!("Локальное USB-устройство обнаружено ({state}), но устройство DroidHub отсутствует в списке"),
        (None,Some(true))=>"Устройство DroidHub в сети, но локальное USB-устройство отключено",
        (None,Some(false))=>"Устройство DroidHub не в сети (офлайн), локальное USB-устройство отключено",
        (None,None)=>"Оба устройства отключены (не обнаружены ни локально, ни на хабе)",
    }.into()
}
fn status(rows: &[Value], s: &str, remote: Option<&Row>) -> String {
    let count = rows.iter().filter(|r| r["serial"] == s).count();
    let local = rows.iter().find(|r| r["serial"] == s);
    let ready = local.map(|r| r["transport"].as_str().is_some_and(|t| valid(rows, s, t)));
    let state = match local.and_then(|r| r["status"].as_str()) {
        Some("offline") => "Офлайн (нет ответа)",
        Some("unauthorized") => "Не авторизован (разрешите на телефоне)",
        Some("conflict") => "Конфликт USB",
        _ => "не готово",
    };
    let mut msg = summary(ready, remote.map(|r| r.online), state);
    if count > 1 {
        msg.push_str(&format!(
            " [Внимание: обнаружено {count} локальных устройств с одинаковым serial]"
        ));
    }
    msg
}
fn choose<T: Clone + PartialEq>(
    ui: &mut egui::Ui,
    label: &str,
    selection: &mut Option<T>,
    items: &[(T, String)],
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(label);
        let value = items
            .iter()
            .find(|(k, _)| Some(k) == selection.as_ref())
            .map(|(_, v)| v.as_str())
            .unwrap_or(if items.is_empty() {
                "Нет доступных устройств"
            } else {
                "Выберите устройство"
            });
        ui.add_enabled_ui(!items.is_empty(), |ui| {
            egui::ComboBox::from_id_salt(label)
                .width(310.)
                .selected_text(value)
                .show_ui(ui, |ui| {
                    for (key, name) in items {
                        ui.selectable_value(selection, Some(key.clone()), name);
                    }
                });
        });
    });
}

impl Panel {
    fn reconcile(&mut self, usb: &[(Pair, String)], remote: &[(String, String)], links: &Links) {
        if !usb.iter().any(|(k, _)| Some(k) == self.usb.as_ref()) {
            self.usb = None;
        }
        if !remote.iter().any(|(k, _)| Some(k) == self.remote.as_ref()) {
            self.remote = None;
        }
        if !self
            .selected
            .as_ref()
            .is_some_and(|(id, s)| links.get(id) == Some(s))
        {
            self.selected = None;
            self.removing = false;
        }
    }
}

// The destination is derived from the connected HTTPS endpoint by Hub::tick.
// Import only the file with that exact key from the Python profile.
fn import_links(source_dir: &Path, target: &Path) -> super::Result<Links> {
    let source = source_dir.join(target.file_name().ok_or(LINKS)?);
    let parent = target.parent().ok_or(LINKS)?;
    if !source_dir.symlink_metadata().is_ok_and(|m| m.is_dir())
        || !source
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= LIMIT)
    {
        return Err(LINKS);
    }
    fs::create_dir_all(parent).map_err(|_| LINKS)?;
    if !parent.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return Err(LINKS);
    }
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(target.with_extension("json.lock"))
        .map_err(|_| LINKS)?;
    lock.try_lock().map_err(|_| "Файл занят")?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| LINKS)?;
    let mut input = fs::File::open(source).map_err(|_| LINKS)?.take(LIMIT + 1);
    if std::io::copy(&mut input, &mut tmp).map_err(|_| LINKS)? > LIMIT {
        return Err(LINKS);
    }
    tmp.flush()
        .and_then(|_| tmp.as_file().sync_all())
        .map_err(|_| LINKS)?;
    let links = load(tmp.path())?;
    tmp.persist_noclobber(target).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            "Привязки Rust Lab уже существуют. Обновите список Hub."
        } else {
            LINKS
        }
    })?;
    Ok(links)
}

impl Hub {
    pub(crate) fn leave_links(&mut self) {
        self.panel = Panel::default();
    }
    pub(crate) fn show_links(&mut self, ui: &mut egui::Ui, rows: &[Value]) -> bool {
        if self.pending.is_some() {
            ui.spinner();
            ui.label("Обновление списка устройств DroidHub…");
            return false;
        }
        if let Some(error) = self.error {
            ui.colored_label(crate::chrome::colors().error, error);
        }
        let Some(path) = self.path.as_ref() else {
            ui.label("Для работы с привязками подключите сервер DroidHub по HTTPS.");
            return ui.button("Подключение Hub…").clicked();
        };
        let source = droidhub_core::paths::desktop_import_dir();
        if self.links.is_empty()
            && path.parent() != Some(source.as_path())
            && path
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            && path
                .file_name()
                .is_some_and(|key| source.join(key).is_file())
            && ui
                .button("Импортировать привязки этого сервера из Desktop 1.0.60")
                .clicked()
        {
            match import_links(&source, path) {
                Ok(links) => {
                    self.links = links;
                    self.confirm = None;
                    self.panel = Panel {
                        message: Some("Привязки скопированы и проверены"),
                        ..Default::default()
                    };
                }
                Err(e) => self.panel.message = Some(e),
            }
        }
        let usb = candidates(rows, &self.links);
        let remote = self
            .rows
            .iter()
            .filter(|r| !self.links.contains_key(&r.id))
            .map(|r| {
                let name = if r.name == r.id || r.name.is_empty() {
                    "DroidHub"
                } else {
                    &r.name
                };
                (r.id.clone(), format!("{name} ({})", r.id))
            })
            .collect::<Vec<_>>();
        let p = &mut self.panel;
        p.reconcile(&usb, &remote, &self.links);
        let mut action = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.group(|ui| {
                ui.set_width(ui.available_width());
                ui.strong("Новая привязка");
                choose(ui, "Готовое USB-устройство:", &mut p.usb, &usb);
                choose(ui, "Устройство DroidHub:", &mut p.remote, &remote);
                if ui
                    .add_enabled(
                        p.usb.is_some() && p.remote.is_some() && !p.removing,
                        egui::Button::new("Привязать"),
                    )
                    .clicked()
                {
                    if let (Some((s, _)), Some(id)) = (&p.usb, &p.remote) {
                        action = Some((id.clone(), Some(s.clone())));
                    }
                }
            });
            if let Some(msg) = p.message {
                ui.label(msg);
            }
            ui.strong("Сохранённые привязки устройств");
            if self.links.is_empty() {
                ui.weak("Нет сохранённых привязок");
                return;
            }
            ui.horizontal_wrapped(|ui| {
                if p.removing {
                    if let Some((id, s)) = &p.selected {
                        ui.label(format!("Удалить привязку USB {s} к DroidHub {id}?"));
                        if ui.button("Подтвердить удаление").clicked() {
                            action = Some((id.clone(), None));
                        }
                        if ui.button("Отмена").clicked() {
                            p.removing = false;
                        }
                    }
                } else if ui
                    .add_enabled(p.selected.is_some(), egui::Button::new("Удалить привязку"))
                    .clicked()
                {
                    p.removing = true;
                }
            });
            egui::ScrollArea::horizontal().show(ui, |ui| {
                egui::Grid::new("saved-usb-hub-links")
                    .striped(true)
                    .max_col_width(270.)
                    .show(ui, |ui| {
                        for label in [
                            "USB Serial",
                            "Модель USB",
                            "ID хаба",
                            "Имя в хабе",
                            "Статус",
                        ] {
                            ui.strong(label);
                        }
                        ui.end_row();
                        for (id, s) in &self.links {
                            let model = rows
                                .iter()
                                .find(|r| r["serial"] == *s)
                                .and_then(|r| r["model"].as_str())
                                .unwrap_or("—");
                            let hub = self.rows.iter().find(|r| &r.id == id);
                            let note = status(rows, s, hub);
                            let pair = (id.clone(), s.clone());
                            for label in [
                                s.as_str(),
                                model,
                                id.as_str(),
                                hub.map_or("—", |r| r.name.as_str()),
                                &note,
                            ] {
                                if ui
                                    .selectable_label(p.selected.as_ref() == Some(&pair), label)
                                    .clicked()
                                {
                                    p.selected = Some(pair.clone());
                                    p.removing = false;
                                }
                            }
                            ui.end_row();
                        }
                    });
            });
        });
        if let Some((id, serial)) = action {
            p.removing = false;
            match change(path, &mut self.links, &id, serial.as_deref()) {
                Ok(()) => {
                    self.confirm = None;
                    *p = Panel::default();
                    p.message = Some(if serial.is_some() {
                        "Привязка сохранена"
                    } else {
                        "Привязка удалена"
                    });
                }
                Err(e) => p.message = Some(e),
            }
        }
        false
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn only_free_unambiguous_transports_can_be_linked() {
        let a = json!({"serial":"A","transport":"1","status":"ready","usb":"1","model":"Pixel"});
        let b = json!({"serial":"B","transport":"2","status":"ready","usb":"2"});
        let links = Links::from([("hub".into(), "B".into())]);
        let usb = candidates(&[a.clone(), b], &links);
        assert_eq!(
            usb,
            vec![(("A".into(), "1".into()), "Pixel (A)".to_owned())]
        );
        assert!(candidates(&[a.clone(), a.clone()], &links).is_empty());
        assert!(status(&[a.clone(), a], "A", None).contains("одинаковым serial"));
    }
    #[test]
    fn reconnect_and_reassigned_pair_disarm_choices() {
        let mut p = Panel {
            usb: Some(("A".into(), "1".into())),
            remote: Some("old".into()),
            selected: Some(("h".into(), "B".into())),
            removing: true,
            ..Default::default()
        };
        p.reconcile(
            &[(("A".into(), "2".into()), "A".into())],
            &[],
            &Links::from([("h".into(), "C".into())]),
        );
        assert!(p.usb.is_none() && p.remote.is_none() && p.selected.is_none() && !p.removing);
    }
    #[test]
    fn all_pair_states_remain_distinguishable() {
        let mut labels = std::collections::BTreeSet::new();
        for local in [None, Some(true), Some(false)] {
            for remote in [None, Some(true), Some(false)] {
                assert!(labels.insert(summary(local, remote, "offline")));
            }
        }
    }

    #[test]
    fn python_registry_keys_and_import_are_isolated_per_server() {
        use super::super::{endpoint, link_path};
        let old = tempfile::tempdir().unwrap();
        let lab = tempfile::tempdir().unwrap();
        let a = link_path(lab.path(), &endpoint("https://Hub.Example.org").unwrap());
        let b = link_path(lab.path(), &endpoint("https://[::1]:8443/lab").unwrap());
        // Generated with Desktop v1.0.60 link_storage.get_storage_path.
        assert_eq!(
            a.file_name().unwrap(),
            "links_7f277f958f6fc9f4eec6f881f96adf05c9b211829dd88001c065b7f4afcb90cb.json"
        );
        assert_eq!(
            b.file_name().unwrap(),
            "links_875946aae96d1c26a3880bf94024294cd84f3f2b9d221a46406484bd1f516da6.json"
        );
        let src = old.path().join(a.file_name().unwrap());
        fs::write(
            &src,
            br#"{"version":1,"links":[{"serial":"A","hub_id":"1"},{"serial":"A","hub_id":"2"}]}"#,
        )
        .unwrap();
        assert!(import_links(old.path(), &a).is_err() && !a.exists());
        let bytes = br#"{"version":1,"links":[{"serial":"A","hub_id":"1"}]}"#;
        fs::write(&src, bytes).unwrap();
        assert!(import_links(old.path(), &b).is_err() && !b.exists());
        assert_eq!(import_links(old.path(), &a).unwrap()["1"], "A");
        assert_eq!(fs::read(&src).unwrap(), bytes);
        fs::write(&src, br#"{"version":1,"links":[]}"#).unwrap();
        assert!(import_links(old.path(), &a).is_err());
        assert_eq!(fs::read(&a).unwrap(), bytes);
    }
    #[test]
    fn render_saved_pair_with_missing_devices() {
        let dir = tempfile::tempdir().unwrap();
        let mut hub = Hub {
            path: Some(dir.path().join("links.json")),
            links: Links::from([("hub1".into(), "usb1".into())]),
            ..Default::default()
        };
        let _ = egui::Context::default().run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| assert!(!hub.show_links(ui, &[])));
        });
        assert_eq!(hub.links["hub1"], "usb1");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
