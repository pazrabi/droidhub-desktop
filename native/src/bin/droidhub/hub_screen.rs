//! Locally confirmed, single-phone screen requests on a running presence bridge.
use super::{body, load, ready, status, valid, Client, Links, Result, ERR};
use droidhub_core::usb::{Device, Manual, Session};
use eframe::egui;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const RECONNECT: &str = "Телефон или привязка изменились. Запустите USB-мост заново.";
const LIMIT: usize = 8 * 1024 * 1024;
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    id: String,
    serial: String,
    tid: String,
}
impl Target {
    pub fn from_selection(links: &Links, selected: &Links) -> Option<Self> {
        if selected.len() != 1 {
            return None;
        }
        let (serial, tid) = selected.first_key_value()?;
        let (id, _) = links.iter().find(|(_, s)| *s == serial)?;
        Some(Self {
            id: id.clone(),
            serial: serial.clone(),
            tid: tid.clone(),
        })
    }
    fn matches(&self, links: &Links, rows: &[Value]) -> bool {
        links.get(&self.id) == Some(&self.serial)
            && ready(rows, &self.serial) == Some(self.tid.as_str())
    }
    pub fn describe(&self) -> String {
        format!("{} · USB {}", self.serial, self.tid)
    }
}

struct Prompt {
    label: String,
    expires: Instant,
    answer: mpsc::Sender<bool>,
}
pub struct Panel {
    rx: mpsc::Receiver<Prompt>,
    pending: Option<Prompt>,
    stopped: Arc<AtomicBool>,
    target: Target,
}
pub struct Gate {
    target: Target,
    tx: mpsc::SyncSender<Prompt>,
    stopped: Arc<AtomicBool>,
    seen: BTreeSet<String>,
    session: Option<Session>,
}
pub fn pair(target: Target) -> (Panel, Gate) {
    let (tx, rx) = mpsc::sync_channel(1);
    let stopped = Arc::new(AtomicBool::new(false));
    (
        Panel {
            rx,
            pending: None,
            stopped: stopped.clone(),
            target: target.clone(),
        },
        Gate {
            target,
            tx,
            stopped,
            seen: BTreeSet::new(),
            session: None,
        },
    )
}
impl Panel {
    pub fn stop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.pending = None;
    }
    pub fn show(&mut self, ui: &mut egui::Ui, target: Option<&Target>, url: &url::Url) -> bool {
        if target != Some(&self.target) {
            return false;
        }
        if self.stopped.load(Ordering::Acquire) {
            return true;
        }
        ui.label(format!("Запросы экрана · {}", self.target.describe()));
        for p in self.rx.try_iter() {
            self.pending = Some(p);
        }
        if let Some(p) = &self.pending {
            if Instant::now() >= p.expires {
                self.pending = None;
                return true;
            }
            ui.group(|ui| {
                ui.strong(format!(
                    "{} запрашивает действие",
                    url.origin().ascii_serialization()
                ));
                egui::ScrollArea::vertical()
                    .id_salt(p.expires)
                    .max_height(130.)
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(&p.label).wrap());
                    });
            });
            let decision = ui
                .push_id(p.expires, |ui| {
                    if ui.button("Разрешить один раз").clicked() {
                        Some(true)
                    } else if ui.button("Отклонить").clicked() {
                        Some(false)
                    } else {
                        None
                    }
                })
                .inner;
            if let Some(yes) = decision {
                let _ = p.answer.send(yes);
                self.pending = None;
            }
        }
        true
    }
}
impl Drop for Panel {
    fn drop(&mut self) {
        self.stop();
    }
}

enum Action {
    Capture,
    Input(Manual),
}
fn parse(data: &Value) -> Option<(Action, String)> {
    let fields = data.as_object()?.len();
    let id = data["device_id"].as_str()?;
    if id.trim().is_empty() || id.chars().count() > 128 || !valid(data["request_id"].as_str()?) {
        return None;
    }
    let coord = |key: &str| data[key].as_u64().filter(|x| *x <= 16383).map(|x| x as u32);
    match data["operation"].as_str()?{
        "screenshot" if fields==3=>Some((Action::Capture,"Отправить снимок всего экрана телефона на Hub. Проверьте, что на нём нет личных данных.".into())),
        "tap" if fields==5=>{
            let (x,y)=(coord("x")?,coord("y")?);
            Some((Action::Input(Manual::Tap(x,y)),format!("Нажатие ({x}, {y})")))
        }
        "swipe" if fields==8=>{
            let (x,y,a,b)=(coord("x1")?,coord("y1")?,coord("x2")?,coord("y2")?);
            let ms=data["duration_ms"].as_u64().filter(|n|(50..=2000).contains(n))? as u32;
            Some((Action::Input(Manual::Swipe(x,y,a,b,ms)),format!("Свайп ({x}, {y}) → ({a}, {b}) за {ms} мс")))
        }
        "type_text" if fields==4=>{
            let text=data["text"].as_str()?;
            if !droidhub_core::usb::valid_text(text){return None}
            Some((Action::Input(Manual::Text(text.into())),format!("Ввести в открытое поле телефона следующий текст. Не подтверждайте пароли или коды доступа.\n{text:?}")))
        }
        "open_url" if fields==6=>{
            let link=droidhub_core::usb::checked_url(data["url"].as_str()?).ok()?;
            let package=data["package"].as_str()?;
            if !package.is_empty() && !droidhub_core::usb::valid_package(package){return None}
            let user=u32::try_from(data["user_id"].as_u64()?).ok()?;
            let app=if package.is_empty(){"по умолчанию"}else{package};
            let profile=if user==0{"текущий".into()}else{user.to_string()};
            let label=format!(
                "Открыть ссылку в приложении {app} · пользователь Android {profile}\n{link}"
            );
            Some((Action::Input(Manual::OpenIn(link.into(),package.into(),user)),label))
        }
        "open_app" if fields==4=>{
            let name=data["package"].as_str()?;
            if !droidhub_core::usb::valid_package(name){return None}
            Some((Action::Input(Manual::Launch(name.into())),format!("Открыть приложение {name}")))
        }
        "key" if fields==4=>{
            let (k,label)=match data["key"].as_str()?{
                "enter"=>(66,"Enter"),"back"=>(4,"Назад"),"home"=>(3,"Домой"),"recents"|"app_switch"=>(187,"Недавние"),
                "volume_up"=>(24,"Громче"),"volume_down"=>(25,"Тише"),"power"=>(26,"Питание"),_=>return None
            };
            Some((Action::Input(Manual::Key(k)),format!("Клавиша «{label}»")))
        }
        _=>None
    }
}
fn clean_png(bytes: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    if bytes.len() > LIMIT {
        return None;
    }
    let (w, h) = super::super::viewer::png_size(bytes).ok()?;
    if u64::from(w) * u64::from(h) > 24_000_000 {
        return None;
    }
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).ok()?;
    let mut out = Zeroizing::new(Vec::new());
    image
        .write_to(
            &mut std::io::Cursor::new(&mut *out),
            image::ImageFormat::Png,
        )
        .ok()?;
    (out.len() <= LIMIT).then_some(out)
}
impl Gate {
    pub fn prepare(&mut self, links: &mut Links, rows: &[Value]) -> Result<()> {
        if !self.target.matches(links, rows) {
            return Err(RECONNECT);
        }
        links.retain(|id, _| *id == self.target.id);
        if self.session.is_none() {
            self.session = Some(Session::open().map_err(|_| RECONNECT)?)
        }
        self.session
            .as_ref()
            .unwrap()
            .check()
            .map_err(|_| RECONNECT)
    }
    fn approve(&self, label: String, expires: Instant) -> bool {
        if self.stopped.load(Ordering::Acquire) || Instant::now() >= expires {
            return false;
        }
        let (answer, rx) = mpsc::channel();
        if self
            .tx
            .try_send(Prompt {
                label,
                expires,
                answer,
            })
            .is_err()
        {
            return false;
        }
        while !self.stopped.load(Ordering::Acquire) && Instant::now() < expires {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(yes) => {
                    return yes && Instant::now() < expires && !self.stopped.load(Ordering::Acquire)
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                _ => {}
            }
        }
        false
    }
    fn current(&self, path: &Path) -> Option<&Session> {
        let session = self.session.as_ref()?;
        session.check().ok()?;
        if load(path).ok()?.get(&self.target.id) != Some(&self.target.serial)
            || self.stopped.load(Ordering::Acquire)
        {
            return None;
        }
        Some(session)
    }
    fn execute(&self, data: &Value, path: &Path, expires: Instant) -> Option<Zeroizing<Vec<u8>>> {
        if data["device_id"] != self.target.id {
            return None;
        }
        let (action, label) = parse(data)?;
        self.current(path)?;
        if !self.approve(label, expires) {
            return None;
        }
        let session = self.current(path)?;
        if Instant::now() >= expires {
            return None;
        }
        let device = Device::new(&self.target.serial, &self.target.tid);
        let result = match action {
            Action::Capture => {
                let bytes = Zeroizing::new(device.read("frame", &Value::Null).ok()?);
                clean_png(&bytes)?
            }
            Action::Input(command) => {
                device
                    .manual(
                        command,
                        &super::super::history::storage_dir().join("device-input"),
                        session,
                    )
                    .ok()?;
                Zeroizing::new(Vec::new())
            }
        };
        self.current(path)?;
        Some(result)
    }
    pub fn serve(&mut self, client: &Client, url: &str, path: &Path) -> Result<()> {
        self.exchange(client, url, |gate, data| {
            gate.execute(data, path, Instant::now() + Duration::from_secs(8))
        })
    }
    fn exchange(
        &mut self,
        client: &Client,
        url: &str,
        execute: impl FnOnce(&Self, &Value) -> Option<Zeroizing<Vec<u8>>>,
    ) -> Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        let endpoint = format!("{url}/screen");
        let res = client
            .http
            .post(&endpoint)
            .header("Authorization", client.auth.as_str())
            .send_empty()
            .map_err(|_| ERR)?;
        status(&res, &[200, 204])?;
        if res.status() == 204 {
            return Ok(());
        }
        let data = body(res)?;
        let req = data["request_id"]
            .as_str()
            .filter(|id| valid(id))
            .ok_or(ERR)?;
        if self.seen.len() >= 4096 {
            return Err(RECONNECT);
        }
        let output = if self.seen.insert(req.into()) {
            execute(self, &data)
        } else {
            None
        };
        if self.stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        let res = client
            .http
            .put(format!("{endpoint}/{req}"))
            .header("Authorization", client.auth.as_str())
            .header("Content-Type", "application/octet-stream")
            .header(
                "X-DroidHub-Result",
                if output.is_some() { "ok" } else { "error" },
            )
            .send(output.as_ref().map(|b| b.as_slice()).unwrap_or_default())
            .map_err(|_| ERR)?;
        status(&res, &[204, 409])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io::{Read, Write},
        thread,
    };
    fn target() -> Target {
        Target {
            id: "dev".into(),
            serial: "serial".into(),
            tid: "7".into(),
        }
    }
    fn request(op: &str) -> Value {
        json!({"request_id":"a".repeat(32),"device_id":"dev","operation":op})
    }
    #[test]
    fn selection_requires_exactly_one_ready_link() {
        let links = Links::from([("dev".into(), "serial".into())]);
        let mut selected = Links::from([("serial".into(), "7".into())]);
        assert!(Target::from_selection(&links, &selected) == Some(target()));
        selected.insert("other".into(), "6".into());
        assert!(Target::from_selection(&links, &selected).is_none());
        let row = json!({"serial":"serial","transport":"7","status":"ready"});
        assert!(target().matches(&links, std::slice::from_ref(&row)));
        assert!(!target().matches(&links, &[row.clone(), row.clone()]));
        assert!(!target().matches(&Links::new(), &[row]));
        assert!(!target().matches(
            &links,
            &[json!({"serial":"serial","transport":"8","status":"ready"})]
        ));
    }
    #[test]
    fn exact_command_shapes_only() {
        let mut v = request("screenshot");
        assert!(matches!(parse(&v), Some((Action::Capture, _))));
        v["x"] = json!(0);
        assert!(parse(&v).is_none());
        v["operation"] = json!("tap");
        v["y"] = json!(16383);
        assert!(matches!(
            parse(&v),
            Some((Action::Input(Manual::Tap(0, 16383)), _))
        ));
        for invalid in [json!(-1), json!(16384), json!(true), json!("4"), json!(1.5)] {
            v["x"] = invalid;
            assert!(parse(&v).is_none());
        }
        let mut v = request("swipe");
        for name in ["x1", "x2", "y1", "y2", "duration_ms"] {
            v[name] = json!(300);
        }
        assert!(parse(&v).is_some());
        v["duration_ms"] = json!(2001);
        assert!(parse(&v).is_none());
        let mut app = request("open_app");
        app["package"] = json!("com.android.settings");
        assert!(parse(&app).is_some());
        app["package"] = json!("com.example;id");
        assert!(parse(&app).is_none());
        let mut v = request("key");
        v["key"] = json!("home");
        assert!(parse(&v).is_some());
        v["key"] = json!("arbitrary");
        assert!(parse(&v).is_none());
        for op in ["type_text", "open_url", "open_app", "shell"] {
            assert!(parse(&request(op)).is_none());
        }
    }
    #[test]
    fn text_and_url_prompts_show_actual_content_and_validate_all_fields() {
        let mut v = request("type_text");
        v["text"] = json!("Hello world");
        let (action, label) = parse(&v).unwrap();
        assert!(label.contains("Hello world"));
        assert!(matches!(action,Action::Input(Manual::Text(t)) if t=="Hello world"));
        for bad in ["", "a\nb", "a%s", "'"] {
            v["text"] = json!(bad);
            assert!(parse(&v).is_none());
        }
        let mut v = request("open_url");
        v["url"] = json!("https://example.org/view");
        v["package"] = json!("com.example.browser");
        v["user_id"] = json!(10);
        let (action, label) = parse(&v).unwrap();
        assert!(matches!(action, Action::Input(Manual::OpenIn(_, _, 10))));
        assert!(
            label.contains("https://example.org/view")
                && label.contains("com.example.browser")
                && label.contains("10")
        );
        for (k, bad) in [
            ("user_id", json!(-1)),
            ("user_id", json!(true)),
            ("url", json!("file:///tmp/x")),
            ("url", json!("https://a:b@example.org")),
            ("package", json!("not valid")),
        ] {
            let mut other = v.clone();
            other[k] = bad;
            assert!(parse(&other).is_none());
        }
    }
    #[test]
    fn each_permission_is_single_use_and_stop_cancels_wait() {
        let (mut panel, gate) = pair(target());
        for yes in [false, true] {
            thread::scope(|scope| {
                let task = scope
                    .spawn(|| gate.approve("test".into(), Instant::now() + Duration::from_secs(2)));
                let p = panel.rx.recv_timeout(Duration::from_secs(1)).unwrap();
                p.answer.send(yes).unwrap();
                assert_eq!(task.join().unwrap(), yes);
            });
        }
        assert!(!gate.approve("expired".into(), Instant::now()));
        assert!(panel.rx.try_recv().is_err());
        thread::scope(|scope| {
            let task = scope
                .spawn(|| gate.approve("test".into(), Instant::now() + Duration::from_secs(3)));
            let _held = panel.rx.recv_timeout(Duration::from_secs(1)).unwrap();
            panel.stop();
            assert!(!task.join().unwrap());
        });
    }
    #[test]
    fn screenshot_reencodes_only_valid_pixels() {
        let mut png = Vec::new();
        image::RgbImage::new(4, 3)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        png.extend_from_slice(b"private-suffix");
        let clean = clean_png(&png).unwrap();
        assert!(!clean.ends_with(b"private-suffix"));
        assert_eq!(image::load_from_memory(&clean).unwrap().width(), 4);
        assert!(clean_png(&png[..25]).is_none());
        png[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(clean_png(&png).is_none());
        assert!(clean_png(&vec![0; LIMIT + 1]).is_none());
    }
    #[test]
    fn local_hub_accepts_binary_then_duplicate_gets_empty_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/session", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for i in 0..4 {
                let mut socket = listener.accept().unwrap().0;
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut buf = Vec::new();
                while !buf.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    socket.read_exact(&mut byte).unwrap();
                    buf.push(byte[0]);
                    assert!(buf.len() < 8192);
                }
                let headers = String::from_utf8(buf).unwrap().to_ascii_lowercase();
                assert!(headers.contains("authorization: bearer fixture"));
                let (code, body) = if i % 2 == 0 {
                    assert!(headers.starts_with("post /session/screen http"));
                    ("200 OK", request("screenshot").to_string())
                } else {
                    assert!(headers
                        .starts_with(&format!("put /session/screen/{} http", "a".repeat(32))));
                    assert!(headers.contains("content-type: application/octet-stream"));
                    let len = headers
                        .lines()
                        .find_map(|s| s.strip_prefix("content-length: "))
                        .unwrap_or("0")
                        .parse::<usize>()
                        .unwrap();
                    assert!(len <= 3);
                    let mut data = vec![0; len];
                    socket.read_exact(&mut data).unwrap();
                    if i == 1 {
                        assert!(headers.contains("x-droidhub-result: ok"));
                        assert_eq!(data, [1, 2, 3]);
                        ("204 No Content", String::new())
                    } else {
                        assert!(headers.contains("x-droidhub-result: error"));
                        assert!(data.is_empty());
                        ("409 Conflict", String::new())
                    }
                };
                write!(
                    socket,
                    "HTTP/1.1 {code}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let client = Client {
            base: url.clone(),
            session: None,
            http: super::super::agent(),
            auth: Zeroizing::new("Bearer fixture".into()),
        };
        let (_panel, mut gate) = pair(target());
        gate.exchange(&client, &url, |_, _| Some(Zeroizing::new(vec![1, 2, 3])))
            .unwrap();
        gate.exchange(&client, &url, |_, _| panic!("replay"))
            .unwrap();
        server.join().unwrap();
    }
}
