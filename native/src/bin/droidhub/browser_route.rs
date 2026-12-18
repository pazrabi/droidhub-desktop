//! Single-use HTTPS observation for one explicitly selected USB browser.
use droidhub_core::usb::{Device, Manual, Session};
use eframe::egui;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    net::IpAddr,
    sync::{Arc, Weak},
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "Вставьте одноразовый HTTPS-билет с ключом результата.";
const BAD: &str = "Точка проверки вернула некорректное подтверждение.";
const TIMEOUT: &str = "Время проверки истекло. Запрос не подтверждён.";
const CANCEL: &str = "Проверка отменена.";
const CHANGED: &str = "USB-подключение изменилось. Нужен новый билет.";

struct Ticket {
    origin: String,
    probe: Zeroizing<String>,
    key: Zeroizing<String>,
}
impl Ticket {
    fn parse(input: &str) -> Result<Self> {
        let raw = input.trim();
        if raw.len() > 512
            || !raw.bytes().all(|b| b.is_ascii_graphic())
            || raw.contains(['?', '\\', '%', '@'])
        {
            return Err(INVALID);
        }
        let (origin, tail) = raw.split_once("/probe/").ok_or(INVALID)?;
        let (probe, key) = tail.split_once('#').ok_or(INVALID)?;
        let valid = |s: &str| {
            s.len() == 48
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        if !valid(probe) || !valid(key) || key == probe {
            return Err(INVALID);
        }
        let (_, authority) = origin.split_once("://").ok_or(INVALID)?;
        if authority.contains(['/', '#']) || authority.ends_with(':') {
            return Err(INVALID);
        }
        let url = url::Url::parse(origin).map_err(|_| INVALID)?;
        if url.scheme() != "https" || url.port() == Some(0) {
            return Err(INVALID);
        }
        let host = url.host_str().ok_or(INVALID)?;
        if host.len() > 253
            || (!host.starts_with('[')
                && host.split('.').any(|label| {
                    label.is_empty()
                        || label.len() > 63
                        || label.starts_with('-')
                        || label.ends_with('-')
                        || !label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                }))
        {
            return Err(INVALID);
        }
        // Reject alternate numeric IP spellings that the URL parser would silently rewrite.
        if let Some(url::Host::Ipv4(_)) = url.host() {
            if authority.split(':').next() != Some(host) {
                return Err(INVALID);
            }
        }
        Ok(Self {
            origin: url.origin().ascii_serialization(),
            probe: Zeroizing::new(probe.into()),
            key: Zeroizing::new(key.into()),
        })
    }
    fn browser(&self) -> String {
        format!("{}/probe/{}", self.origin, self.probe.as_str())
    }
    fn result_url(&self) -> Zeroizing<String> {
        Zeroizing::new(format!("{}/result/{}", self.origin, self.key.as_str()))
    }
}

#[derive(Debug, PartialEq)]
enum State {
    Pending,
    Observed(IpAddr, chrono::DateTime<chrono::FixedOffset>),
}
fn decode(t: &Ticket, claim: bool, status: u16, mime: &str, bytes: &[u8]) -> Result<State> {
    match status {
        409 if claim => return Err("Билет уже использован. Создайте новый."),
        404 => return Err("Билет недоступен. Проверьте срок действия."),
        200 => {}
        _ => return Err(BAD),
    }
    if bytes.len() > 4096
        || !mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
    {
        return Err(BAD);
    }
    let data: Value = serde_json::from_slice(bytes).map_err(|_| BAD)?;
    if data["probe"] != t.probe.as_str() {
        return Err(BAD);
    }
    match data["state"].as_str() {
        Some("pending") => Ok(State::Pending),
        Some("expired") => Err(TIMEOUT),
        Some("observed") if !claim && data["scope"] == "one_time_https_request" => {
            let ip = data["source_ip"]
                .as_str()
                .ok_or(BAD)?
                .parse::<IpAddr>()
                .map_err(|_| BAD)?;
            let stamp =
                chrono::DateTime::parse_from_rfc3339(data["observed_at"].as_str().ok_or(BAD)?)
                    .map_err(|_| BAD)?;
            if stamp.offset().local_minus_utc() != 0 {
                return Err(BAD);
            }
            Ok(State::Observed(ip, stamp))
        }
        _ => Err(BAD),
    }
}
fn request(t: &Ticket, claim: bool, remaining: Duration) -> Result<State> {
    send(&droidhub_core::hub_client::agent(), t, claim, remaining)
}
fn send(agent: &ureq::Agent, t: &Ticket, claim: bool, remaining: Duration) -> Result<State> {
    let url = t.result_url();
    let timeout = Some(remaining.min(Duration::from_secs(4)));
    let mut res = if claim {
        agent
            .post(url.as_str())
            .header("Accept", "application/json")
            .config()
            .timeout_global(timeout)
            .build()
            .send_empty()
    } else {
        agent
            .get(url.as_str())
            .header("Accept", "application/json")
            .config()
            .timeout_global(timeout)
            .build()
            .call()
    }
    .map_err(|_| "Не удалось связаться с HTTPS-точкой. Проверьте адрес и сертификат.")?;
    let status = res.status().as_u16();
    if status != 200 {
        return decode(t, claim, status, "", &[]);
    }
    let mime = res
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .ok_or(BAD)?
        .to_owned();
    let bytes = res
        .body_mut()
        .with_config()
        .limit(4096)
        .read_to_vec()
        .map_err(|_| BAD)?;
    decode(t, claim, status, &mime, &bytes)
}

fn observe(
    t: &Ticket,
    deadline: Instant,
    mut check: impl FnMut() -> Result<()>,
    mut status: impl FnMut(bool, Duration) -> Result<State>,
    launch: impl FnOnce(String) -> Result<()>,
    pause: impl Fn(Duration),
) -> Result<String> {
    let left = || {
        deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(TIMEOUT)
    };
    check()?;
    if status(true, left()?)? != State::Pending {
        return Err(BAD);
    }
    check()?;
    left()?;
    launch(t.browser())?;
    loop {
        check()?;
        let state = status(false, left()?)?;
        check()?;
        let remaining = left()?;
        if let State::Observed(ip, stamp) = state {
            return Ok(format!(
                "Браузер · {ip} · {} UTC",
                stamp.format("%d.%m.%Y %H:%M:%S")
            ));
        }
        pause(remaining.min(Duration::from_millis(750)));
    }
}

fn run(t: Ticket, serial: String, transport: String, alive: Weak<()>) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(90);
    let session = Session::open().map_err(|_| CHANGED)?;
    let device = Device::new(&serial, &transport);
    let guard = || {
        if alive.upgrade().is_none() {
            return Err(CANCEL);
        }
        session.check().map_err(|_| CHANGED)
    };
    let verify = || {
        guard()?;
        device
            .read("transport", &Value::Null)
            .map_err(|_| CHANGED)?;
        guard()
    };
    verify()?;
    let answer = observe(
        &t,
        deadline,
        guard,
        |claim, left| request(&t, claim, left),
        |url| {
            verify()?;
            device
                .manual(
                    Manual::BrowserProbe(url),
                    &super::history::storage_dir().join("device-input"),
                    &session,
                )
                .map_err(|e| match e {
                    "INPUT_OUTCOME_UNKNOWN" => {
                        "Запуск браузера не подтверждён. Проверьте журнал ввода."
                    }
                    "INPUT_BUSY_OR_PENDING" => "Телефон занят или ожидает сверки ввода.",
                    _ => "Не удалось открыть браузер на выбранном телефоне.",
                })
        },
        thread::sleep,
    )?;
    verify()?;
    Ok(answer)
}

#[derive(Default)]
pub(super) struct Panel {
    text: Zeroizing<String>,
    alive: Arc<()>,
    task: Option<thread::JoinHandle<Result<String>>>,
    message: Option<Result<String>>,
}
impl Panel {
    pub(super) fn busy(&self) -> bool {
        self.task.is_some()
    }
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        selected: &BTreeMap<String, String>,
        enabled: bool,
    ) {
        if self.task.as_ref().is_some_and(|j| j.is_finished()) {
            self.message = Some(
                self.task
                    .take()
                    .unwrap()
                    .join()
                    .unwrap_or(Err("Проверка прервана.")),
            );
        }
        if self.busy() {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        ui.collapsing(
            "Исходящий IP через браузер Android",
            |ui| self.controls(ui, selected, enabled),
        );
    }
    fn controls(&mut self, ui: &mut egui::Ui, selected: &BTreeMap<String, String>, enabled: bool) {
        if selected.len() != 1 {
            ui.weak("Выберите один телефон в парке.");
            return;
        }
        let (s, t) = selected.first_key_value().unwrap();
        ui.label(format!("Телефон · {s}"));
        if self.busy() {
            ui.spinner();
            if ui.button("Отменить проверку").clicked() {
                self.alive = Arc::new(());
                self.task = None;
                self.message = Some(Err(CANCEL));
            }
            return;
        }
        ui.weak("Вставьте билет своей HTTPS-точки. Она увидит подключения компьютера и телефона. Подтверждается только один запрос браузера. Результат не сохраняется.");
        let input = ui.add(
            egui::TextEdit::singleline(&mut *self.text)
                .password(true)
                .char_limit(513)
                .hint_text("Одноразовый HTTPS-билет"),
        );
        if input.changed() {
            self.message = None;
        }
        if self.text.len() >= 513 {
            ui.weak(INVALID);
            return;
        }
        if let Some(m) = &self.message {
            match m {
                Ok(v) => ui.label(v),
                Err(e) => ui.colored_label(crate::chrome::colors().error, *e),
            };
        }
        if self.text.is_empty() {
            return;
        }
        match Ticket::parse(&self.text) {
            Ok(ticket) => {
                ui.label(format!("Точка проверки · {}", ticket.origin));
                if ui
                    .add_enabled(
                        enabled,
                        egui::Button::new("Использовать билет и открыть браузер"),
                    )
                    .clicked()
                {
                    self.text = Zeroizing::default();
                    self.message = None;
                    let (serial, tid, alive) = (s.clone(), t.clone(), Arc::downgrade(&self.alive));
                    self.task = Some(thread::spawn(move || run(ticket, serial, tid, alive)));
                }
            }
            Err(e) => {
                ui.weak(e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;
    fn raw() -> String {
        format!(
            "https://example.test:8443/probe/{}#{}",
            "a".repeat(48),
            "b".repeat(48)
        )
    }
    fn ticket() -> Ticket {
        Ticket::parse(&raw()).unwrap()
    }
    fn observed() -> Value {
        json!({"probe":"a".repeat(48),"state":"observed","source_ip":"2001:db8::1","scope":"one_time_https_request","observed_at":"2026-11-25T10:00:00+00:00"})
    }
    fn parse(data: &Value) -> Result<State> {
        decode(
            &ticket(),
            false,
            200,
            "application/json; charset=utf-8",
            data.to_string().as_bytes(),
        )
    }
    #[test]
    fn splits_keys_and_canonicalizes_ipv6() {
        let t = Ticket::parse(&raw().replace("example.test", "[2001:db8::1]")).unwrap();
        assert_eq!(
            t.browser(),
            format!("https://[2001:db8::1]:8443/probe/{}", "a".repeat(48))
        );
        assert_eq!(
            t.result_url().as_str(),
            format!("https://[2001:db8::1]:8443/result/{}", "b".repeat(48))
        );
        assert!(!t.origin.contains("probe"));
    }
    #[test]
    fn malformed_tickets_never_echo_values() {
        for bad in [
            "u:p@example.test",
            "example.test/path",
            "example.test\\test",
            "example.test%25",
            "example.test?",
            "[::1]suffix",
            "-bad.test",
            "bad_.test",
            "127.1",
            "0x7f000001",
            "example..test",
            "",
        ] {
            assert_eq!(
                Ticket::parse(&raw().replace("example.test", bad)).err(),
                Some(INVALID)
            );
        }
        for bad in [
            raw().replace("https", "http"),
            raw().replace(":8443", ":0"),
            raw().replace(":8443", ":65536"),
            raw().replace("/probe/", "/result/"),
            raw().replace('#', "?#"),
            raw().replace(&"b".repeat(48), &"a".repeat(48)),
            raw().replace(&"b".repeat(48), &"b".repeat(47)),
            raw().replace(&"b".repeat(48), &"B".repeat(48)),
        ] {
            assert_eq!(Ticket::parse(&bad).err(), Some(INVALID));
        }
    }
    #[test]
    fn only_observation_for_this_probe_in_utc_is_accepted() {
        assert!(matches!(
            parse(&observed()),
            Ok(State::Observed(IpAddr::V6(_), _))
        ));
        for (field, bad) in [
            ("probe", "foreign"),
            ("scope", "other"),
            ("state", "wrong"),
            ("observed_at", "2026-11-25T10:00:00+03:00"),
            ("observed_at", "yesterday"),
            ("source_ip", "example.test"),
            ("source_ip", "fe80::1%en0"),
        ] {
            let mut v = observed();
            v[field] = bad.into();
            assert_eq!(parse(&v), Err(BAD));
        }
        let mut v = observed();
        v["source_ip"] = "192.0.2.1".into();
        assert!(matches!(parse(&v), Ok(State::Observed(IpAddr::V4(_), _))));
        v["state"] = "expired".into();
        assert_eq!(parse(&v), Err(TIMEOUT));
    }
    #[test]
    fn http_errors_oversize_and_premature_observation_fail_closed() {
        let t = ticket();
        let data = observed().to_string();
        for status in [200, 301, 302, 404, 409, 500] {
            assert!(decode(&t, true, status, "application/json", data.as_bytes()).is_err());
        }
        assert!(decode(&t, false, 200, "text/plain", data.as_bytes()).is_err());
        assert!(decode(
            &t,
            false,
            200,
            "application/json",
            format!("{data:4097}").as_bytes()
        )
        .is_err());
    }
    #[test]
    fn claims_once_then_opens_and_polls_without_sending_the_key() {
        let calls = Cell::new(0);
        let opened = Cell::new(false);
        let result = observe(
            &ticket(),
            Instant::now() + Duration::from_secs(2),
            || Ok(()),
            |claim, _| {
                assert_eq!(claim, calls.get() == 0);
                assert_eq!(opened.get(), !claim);
                calls.set(calls.get() + 1);
                if calls.get() < 3 {
                    Ok(State::Pending)
                } else {
                    parse(&observed())
                }
            },
            |url| {
                assert_eq!(calls.get(), 1);
                assert_eq!(url, ticket().browser());
                opened.set(true);
                Ok(())
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(calls.get(), 3);
        assert!(result.contains("2001:db8::1"));
        assert!(!result.contains("probe"));
    }
    #[test]
    fn disconnect_and_cancel_discard_results_at_every_boundary() {
        for stop_at in 1..=4 {
            let count = Cell::new(0);
            let opened = Cell::new(false);
            let result = observe(
                &ticket(),
                Instant::now() + Duration::from_secs(2),
                || {
                    count.set(count.get() + 1);
                    if count.get() == stop_at {
                        Err(CHANGED)
                    } else {
                        Ok(())
                    }
                },
                |claim, _| {
                    if claim {
                        Ok(State::Pending)
                    } else {
                        parse(&observed())
                    }
                },
                |_| {
                    opened.set(true);
                    Ok(())
                },
                |_| panic!(),
            );
            assert_eq!(result, Err(CHANGED));
            assert_eq!(opened.get(), stop_at > 2);
        }
        assert_eq!(
            observe(
                &ticket(),
                Instant::now(),
                || Err(CANCEL),
                |_, _| panic!(),
                |_| panic!(),
                |_| panic!()
            ),
            Err(CANCEL)
        );
        assert_eq!(
            observe(
                &ticket(),
                Instant::now(),
                || Ok(()),
                |_, _| panic!(),
                |_| panic!(),
                |_| panic!()
            ),
            Err(TIMEOUT)
        );
        assert_eq!(
            observe(
                &ticket(),
                Instant::now() + Duration::from_secs(2),
                || Ok(()),
                |_, _| Err(BAD),
                |_| panic!(),
                |_| panic!()
            ),
            Err(BAD)
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
#[ignore = "local TLS integration requires the standalone endpoint and openssl"]
fn loopback_browser_tls() {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
    };
    let dir = tempfile::tempdir().unwrap();
    let openssl = |args: &[&str]| {
        assert!(Command::new("openssl")
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    };
    openssl(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-days",
        "1",
        "-subj",
        "/CN=LocalTestCA",
        "-keyout",
        "ca.key",
        "-out",
        "ca.pem",
    ]);
    openssl(&[
        "req",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-subj",
        "/CN=localhost",
        "-keyout",
        "server.key",
        "-out",
        "server.csr",
    ]);
    std::fs::write(
        dir.path().join("extensions"),
        b"subjectAltName=IP:127.0.0.1\nbasicConstraints=CA:FALSE\n",
    )
    .unwrap();
    openssl(&[
        "x509",
        "-req",
        "-in",
        "server.csr",
        "-CA",
        "ca.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-out",
        "server.pem",
        "-days",
        "1",
        "-extfile",
        "extensions",
    ]);
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let origin = format!("https://127.0.0.1:{port}");
    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut server = Server(
        Command::new(std::env::var_os("DROIDHUB_TEST_ROUTE_PROBE").unwrap())
            .current_dir(dir.path())
            .args([
                "--origin",
                &origin,
                "--port",
                &port.to_string(),
                "--certificate",
                "server.pem",
                "--key",
                "server.key",
                "--desktop",
                "--ttl",
                "10",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = Zeroizing::new(String::new());
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let ticket = Ticket::parse(&line).unwrap();
    let ca = ureq::tls::Certificate::from_pem(&std::fs::read(dir.path().join("ca.pem")).unwrap())
        .unwrap();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::Specific(Arc::new(vec![ca])))
                .build(),
        )
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into();
    assert!(request(&ticket, true, Duration::from_secs(2)).is_err());
    let result = observe(
        &ticket,
        Instant::now() + Duration::from_secs(5),
        || Ok(()),
        |claim, left| send(&agent, &ticket, claim, left),
        |url| {
            let response = agent.get(&url).call().map_err(|_| BAD)?;
            assert_eq!(response.status(), 200);
            assert_eq!(response.headers()["cache-control"], "no-store");
            Ok(())
        },
        thread::sleep,
    )
    .unwrap();
    assert!(result.contains("127.0.0.1"));
    assert!(send(&agent, &ticket, true, Duration::from_secs(2)).is_err());
}
