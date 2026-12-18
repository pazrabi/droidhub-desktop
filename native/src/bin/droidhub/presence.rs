#[path = "hub_screen.rs"]
mod hub_screen;
use super::hub::{agent, load, Links};
use droidhub_core::usb::{Device, Session};
use eframe::egui;
use serde_json::{json, Value};
use std::{path::Path, sync::mpsc, thread, time::Duration};
use url::Url;
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, &'static str>;
const ERR: &str = "Не удалось обновить USB-мост";
fn valid(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
fn route(url: &Url) -> Result<String> {
    if url.scheme() != "https" {
        return Err(ERR);
    }
    Ok(format!(
        "{}/usb-presence/session",
        url.as_str().strip_suffix("/devices").ok_or(ERR)?
    ))
}
fn ready<'a>(rows: &'a [Value], serial: &str) -> Option<&'a str> {
    let mut found = rows.iter().filter(|v| v["serial"] == serial);
    let r = found.next()?;
    if found.next().is_some()
        || r["status"] != "ready"
        || serial.contains(':')
        || serial.to_ascii_lowercase().starts_with("emulator-")
    {
        return None;
    }
    r["transport"].as_str()
}
fn snapshot(links: &Links, rows: &[Value], battery: bool) -> Value {
    let ids: Vec<_> = links
        .iter()
        .filter_map(|(id, s)| ready(rows, s).map(|_| id))
        .collect();
    let mut payload = json!({"device_ids":ids});
    if battery {
        payload["read_battery"] = json!(true)
    }
    payload
}
fn status(response: &ureq::http::Response<ureq::Body>, allowed: &[u16]) -> Result<()> {
    match response.status().as_u16() {
        401 | 403 => Err("Hub отклонил токен USB-моста"),
        code if allowed.contains(&code) => Ok(()),
        _ => Err(ERR),
    }
}
fn body(mut response: ureq::http::Response<ureq::Body>) -> Result<Value> {
    let data = response
        .body_mut()
        .with_config()
        .limit(16384)
        .read_to_vec()
        .map_err(|_| ERR)?;
    serde_json::from_slice(&data).map_err(|_| ERR)
}
struct Client {
    http: ureq::Agent,
    base: String,
    auth: Zeroizing<String>,
    session: Option<String>,
}
impl Client {
    fn connect(&mut self) -> Result<String> {
        if let Some(url) = &self.session {
            return Ok(url.clone());
        }
        let res = self
            .http
            .post(&self.base)
            .header("Authorization", self.auth.as_str())
            .send_empty()
            .map_err(|_| ERR)?;
        status(&res, &[200, 201])?;
        let data = body(res)?;
        let id = data["session_id"]
            .as_str()
            .filter(|v| valid(v))
            .ok_or(ERR)?;
        let url = format!("{}/{id}", self.base);
        self.session = Some(url.clone());
        Ok(url)
    }
    fn put(&self, url: &str, payload: Value) -> Result<()> {
        let r = self
            .http
            .put(url)
            .header("Authorization", self.auth.as_str())
            .header("Content-Type", "application/json")
            .send(payload.to_string())
            .map_err(|_| ERR)?;
        status(&r, &[200, 204])
    }
    fn close(&mut self) {
        if let Some(url) = self.session.take() {
            let _ = self
                .http
                .delete(url)
                .header("Authorization", self.auth.as_str())
                .call();
        }
    }
    fn battery(&self, url: &str, links: &Links, rows: &[Value], path: &Path) -> Result<()> {
        let r = self
            .http
            .post(format!("{url}/battery"))
            .header("Authorization", self.auth.as_str())
            .send_empty()
            .map_err(|_| ERR)?;
        status(&r, &[200, 204])?;
        if r.status() == 204 {
            return Ok(());
        }
        let data = body(r)?;
        if data.as_object().is_none_or(|o| o.len() != 2) {
            return Err(ERR);
        }
        let req = data["request_id"]
            .as_str()
            .filter(|v| valid(v))
            .ok_or(ERR)?;
        let id = data["device_id"].as_str().ok_or(ERR)?;
        let output = (|| {
            let s = links.get(id)?;
            let t = ready(rows, s)?;
            let session = Session::open().ok()?;
            if load(path).ok()?.get(id)? != s {
                return None;
            }
            let bytes = Device::new(s, t).read("battery", &Value::Null).ok()?;
            session.check().ok()?;
            if bytes.len() > 16384 || load(path).ok()?.get(id)? != s {
                return None;
            }
            let text = String::from_utf8(bytes).ok()?;
            if text.trim().is_empty() {
                return None;
            }
            Some(text)
        })();
        self.put(&format!("{url}/battery/{req}"), json!({"output":output}))
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.close()
    }
}
#[derive(Default, Clone)]
struct Latest(std::sync::Arc<std::sync::Mutex<Option<String>>>);
impl Latest {
    fn set(&self, value: String) {
        *self.0.lock().unwrap() = Some(value)
    }
    fn take(&self) -> Option<String> {
        self.0.lock().unwrap().take()
    }
}

#[derive(Default)]
struct Schedule {
    failures: u32,
}
impl Schedule {
    fn after(&mut self, success: bool) -> Duration {
        if success {
            self.failures = 0;
            Duration::from_secs(3)
        } else {
            self.failures = (self.failures + 1).min(6);
            Duration::from_secs((1u64 << (self.failures - 1)).min(30))
        }
    }
}

struct Job {
    panel: Option<hub_screen::Panel>,
    stop: mpsc::Sender<()>,
    updates: Latest,
    worker: thread::JoinHandle<()>,
}
#[derive(Default)]
pub struct Bridge {
    token: Zeroizing<String>,
    battery: bool,
    job: Option<Job>,
    screen_target: Option<hub_screen::Target>,
    message: String,
}
impl Bridge {
    pub fn leave_screen(&mut self) {
        self.screen_target = None;
        if self.job.as_ref().is_some_and(|job| job.panel.is_some()) {
            self.stop();
        }
    }
    pub fn stop(&mut self) {
        self.token = Default::default();
        self.battery = false;
        self.screen_target = None;
        if let Some(panel) = self.job.as_mut().and_then(|j| j.panel.as_mut()) {
            panel.stop();
        }
        if let Some(j) = &self.job {
            let _ = j.stop.send(());
            self.message = "Остановка USB-моста…".into();
        }
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        url: &Url,
        path: &Path,
        inventory_token: &str,
        links: &Links,
        selected: &Links,
    ) {
        let linked = !links.is_empty();
        let target = hub_screen::Target::from_selection(links, selected);
        if self.screen_target != target {
            self.screen_target = None;
        }
        if self.job.as_ref().is_some_and(|j| j.worker.is_finished()) {
            let job = self.job.take().unwrap();
            self.message = job
                .updates
                .take()
                .unwrap_or_else(|| "USB-мост остановлен".into());
            if job.worker.join().is_err() {
                self.message = "Сбой USB-моста".into()
            }
        }
        if let Some(panel) = self.job.as_mut().and_then(|j| j.panel.as_mut()) {
            if !panel.show(ui, target.as_ref(), url) {
                self.stop();
            }
        }
        if let Some(j) = &self.job {
            if let Some(message) = j.updates.take() {
                self.message = message
            }
            ui.ctx().request_repaint_after(Duration::from_millis(500));
            if ui.button("Остановить USB-мост").clicked() {
                self.stop()
            }
        } else {
            ui.collapsing("USB-мост", |ui| {
                ui.label(
                    "Каждые 3 с отправлять на Hub идентификаторы связанных готовых телефонов.",
                );
                ui.checkbox(
                    &mut self.battery,
                    "Разрешить Hub запрашивать сведения о батарее",
                );
                if let Some(t)=target {
                    let mut enabled=self.screen_target.is_some();
                    if ui.checkbox(&mut enabled,format!("Запросы экрана с подтверждением · {}",t.describe())).changed(){
                        self.screen_target=enabled.then_some(t);
                    }
                    if enabled {ui.weak("Мост будет передавать только выбранное устройство. Каждый запрос, включая ввод текста и открытие ссылок, требует подтверждения здесь в течение 8 с.");}
                }else{ui.weak("Для запросов экрана выберите один связанный телефон в Парке.");}
                ui.add(
                    egui::TextEdit::singleline(&mut *self.token)
                        .password(true)
                        .hint_text("Отдельный токен моста"),
                );
                if !linked {
                    ui.weak("Сначала свяжите устройство с USB.");
                }
                if ui
                    .add_enabled(linked, egui::Button::new("Запустить USB-мост"))
                    .clicked()
                {
                    if self.token.is_empty()
                        || self.token.as_str() == inventory_token
                        || !self.token.bytes().all(|b| b.is_ascii_graphic())
                    {
                        self.message = "Введите отдельный токен моста".into();
                        return;
                    }
                    let Ok(base) = route(url) else { return };
                    let auth = Zeroizing::new(format!("Bearer {}", self.token.as_str()));
                    self.token = Default::default();
                    let path = path.to_owned();
                    let battery = self.battery;
                    let (stop, rx) = mpsc::channel();
                    let updates=Latest::default();
                    let tx=updates.clone();
                    let (panel,mut gate)=self.screen_target.take().map(hub_screen::pair).unzip();
                    let worker = thread::spawn(move || {
                        let mut schedule=Schedule::default();
                        let mut client = Client {
                            http: agent(),
                            base,
                            auth,
                            session: None,
                        };
                        loop {
                            if !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                                break;
                            }
                            let result: Result<Option<usize>> = (|| {
                                let mut links = load(&path)?;
                                let rows =
                                    droidhub_core::scan(false).map_err(|_| "Нет ответа от ADB")?;
                                if let Some(g)=&mut gate {g.prepare(&mut links,&rows)?;}
                                let mut payload = snapshot(&links, &rows, battery);
                                if gate.is_some(){payload["control_screen"]=json!(true);}
                                let n = payload["device_ids"].as_array().unwrap().len();
                                let url = client.connect()?;
                                if !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                                    return Ok(None);
                                }
                                client.put(&url, payload)?;
                                if !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {return Ok(None);}
                                if battery {
                                    client.battery(&url, &links, &rows, &path)?;
                                }
                                if let Some(g)=&mut gate {g.serve(&client,&url,&path)?;}
                                Ok(Some(n))
                            })();
                            let delay=match result{
                                Ok(Some(n))=>{
                                    tx.set(format!("USB-мост · устройств передано {n}"));
                                    schedule.after(true)
                                }
                                Ok(None)=>break,
                                Err(e)=>{
                                    client.close();
                                    if gate.is_some() || e=="Hub отклонил токен USB-моста"{
                                        tx.set(format!("{e}. Мост остановлен."));
                                        return;
                                    }
                                    let delay=schedule.after(false);
                                    tx.set(format!("{e}. Повтор через {} с",delay.as_secs()));
                                    delay
                                }
                            };
                            if !matches!(rx.recv_timeout(delay),Err(mpsc::RecvTimeoutError::Timeout)){break;}
                        }
                        client.close();
                        tx.set("USB-мост остановлен".into());
                    });
                    self.job = Some(Job {
                        panel,stop,
                        updates,
                        worker,
                    });
                    self.message = "Подключение USB-моста…".into();
                }
            });
        }
        if !self.message.is_empty() {
            ui.label(&self.message);
        }
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop();
        if let Some(j) = self.job.take() {
            let _ = j.worker.join();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filters_and_sorts() {
        let links = Links::from([
            ("hub-2".into(), "B".into()),
            ("hub-1".into(), "A".into()),
            ("hub-3".into(), "C".into()),
        ]);
        let mut rows = vec![
            json!({"serial":"A","status":"ready","transport":"2"}),
            json!({"serial":"B","status":"ready","transport":"1"}),
            json!({"serial":"C","status":"offline"}),
        ];
        assert_eq!(
            snapshot(&links, &rows, false),
            json!({"device_ids":["hub-1","hub-2"]})
        );
        rows.push(rows[1].clone());
        assert_eq!(
            snapshot(&links, &rows, true),
            json!({"device_ids":["hub-1"],"read_battery":true})
        );
    }
    #[test]
    fn endpoint_and_ids() {
        assert_eq!(
            route(&Url::parse("https://example.org/a/api/devices").unwrap()).unwrap(),
            "https://example.org/a/api/usb-presence/session"
        );
        assert!(route(&Url::parse("http://localhost/api/devices").unwrap()).is_err());
        assert!(valid(&"a".repeat(32)));
        assert!(!valid(&"A".repeat(32)));
        assert!(!valid("../session"));
    }
}
#[test]
fn mock_bridge_lifecycle() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!(
        "http://{}/api/usb-presence/session",
        listener.local_addr().unwrap()
    );
    let server = thread::spawn(move || {
        for (i, method) in ["POST", "PUT", "DELETE"].iter().enumerate() {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut headers = vec![];
            while !headers.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                socket.read_exact(&mut b).unwrap();
                headers.push(b[0]);
                assert!(headers.len() < 8192)
            }
            let text = String::from_utf8(headers).unwrap().to_ascii_lowercase();
            let suffix = if i == 0 {
                String::new()
            } else {
                format!("/{}", "a".repeat(32))
            };
            assert!(text.starts_with(&format!(
                "{} /api/usb-presence/session{suffix} http",
                method.to_lowercase()
            )));
            assert!(text.contains("authorization: bearer fixture"));
            if i == 1 {
                let len: usize = text
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut bytes = vec![0; len];
                socket.read_exact(&mut bytes).unwrap();
                assert_eq!(
                    serde_json::from_slice::<Value>(&bytes).unwrap(),
                    json!({"device_ids":["id"]})
                );
            }
            let body = if i == 0 {
                json!({"session_id":"a".repeat(32)}).to_string()
            } else {
                String::new()
            };
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut client = Client {
        base,
        http: agent(),
        session: None,
        auth: Zeroizing::new("Bearer fixture".to_owned()),
    };
    let address = client.connect().unwrap();
    assert_eq!(client.connect().unwrap(), address);
    client.put(&address, json!({"device_ids":["id"]})).unwrap();
    drop(client);
    server.join().unwrap();
}

#[test]
fn reconnect_delay_is_bounded_and_resets_after_success() {
    let mut schedule = Schedule::default();
    for seconds in [1, 2, 4, 8, 16, 30, 30, 30] {
        assert_eq!(schedule.after(false), Duration::from_secs(seconds));
    }
    assert_eq!(schedule.after(true), Duration::from_secs(3));
    assert_eq!(schedule.after(false), Duration::from_secs(1));
}
#[test]
fn hidden_tab_retains_current_bridge_state_only() {
    let latest = Latest::default();
    let worker = latest.clone();
    for i in 0..100 {
        worker.set(i.to_string());
    }
    worker.set("stopped".into());
    assert_eq!(latest.take().as_deref(), Some("stopped"));
    assert!(latest.take().is_none());
}
