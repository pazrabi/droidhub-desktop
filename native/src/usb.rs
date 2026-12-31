//! Fixed ADB services. No user-provided shell commands.
use serde_json::Value;
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

type Probe<T> = Result<T, &'static str>;
const FAILED: &str = "PROBE_FAILED";
const CHANGED: &str = "USB_SESSION_CHANGED";
fn code(e: io::Error) -> &'static str {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => "TIMEOUT",
        io::ErrorKind::ConnectionRefused | io::ErrorKind::UnexpectedEof => "USB_DISCONNECTED",
        _ => FAILED,
    }
}
fn connect(addr: SocketAddr) -> Probe<TcpStream> {
    let t = Duration::from_secs(3);
    let s = TcpStream::connect_timeout(&addr, t).map_err(code)?;
    s.set_read_timeout(Some(t)).map_err(code)?;
    s.set_write_timeout(Some(t)).map_err(code)?;
    Ok(s)
}
fn select(s: &mut TcpStream, service: &str) -> Probe<()> {
    s.write_all(format!("{:04x}{service}", service.len()).as_bytes())
        .map_err(code)?;
    let mut reply = [0; 4];
    s.read_exact(&mut reply).map_err(code)?;
    if &reply != b"OKAY" {
        return Err(FAILED);
    }
    Ok(())
}
pub fn valid_package(name: &str) -> bool {
    (3..=225).contains(&name.len())
        && name.contains('.')
        && name.split('.').all(|segment| {
            let mut bytes = segment.bytes();
            bytes
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
                && bytes.all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
}

pub struct Device<'a> {
    addr: SocketAddr,
    serial: &'a str,
    transport: &'a str,
}
impl<'a> Device<'a> {
    pub fn new(serial: &'a str, transport: &'a str) -> Self {
        Self {
            addr: crate::adb_addr(),
            serial,
            transport,
        }
    }
    fn check(&self) -> Probe<()> {
        if self
            .transport
            .parse::<u64>()
            .map_or(true, |n| n == 0 || n.to_string() != self.transport)
        {
            return Err(CHANGED);
        }
        let rows = super::scan_at(self.addr).map_err(code)?;
        let row = rows
            .iter()
            .find(|r| r["serial"] == self.serial)
            .ok_or("USB_DISCONNECTED")?;
        if row["state"] == "unauthorized" {
            return Err("ADB_UNAUTHORIZED");
        }
        if row["status"] != "ready" || row["transport"] != self.transport {
            return Err(CHANGED);
        }
        let serial = super::request(
            connect(self.addr)?,
            &format!("host-transport-id:{}:get-serialno", self.transport),
        )
        .map_err(code)?;
        if serial.trim() != self.serial {
            return Err(CHANGED);
        }
        Ok(())
    }
    pub fn read(&self, step: &str, params: &Value) -> Probe<Vec<u8>> {
        self.read_in_session(step, params, None)
    }
    pub fn read_in_session(
        &self,
        step: &str,
        params: &Value,
        session: Option<&Session>,
    ) -> Probe<Vec<u8>> {
        let service = match step {
            "transport" => {
                self.check()?;
                return Ok(vec![]);
            }
            "android_version" => "exec:getprop ro.build.version.release".into(),
            "boot" => "exec:getprop sys.boot_completed".into(),
            "storage" => "exec:df -k /data".into(),
            "memory" => "exec:cat /proc/meminfo".into(),
            "network" => "exec:dumpsys connectivity".into(),
            "wifi_status" => "exec:cmd wifi status".into(),
            "proxy" => "exec:settings get global http_proxy".into(),
            "proxy_settings" => "exec:for k in global_http_proxy_pac http_proxy global_http_proxy_host global_http_proxy_port global_http_proxy_exclusion_list private_dns_mode; do settings get global $k; done".into(),
            "vpn_owner" => "exec:dumpsys vpn_management".into(),
            "public_ip" => concat!(
                "exec:curl -q -fsS --max-time 6 --max-filesize 16384 https://api.country.is 2>/dev/null",
                " || { r=$( (printf 'GET /json/?fields=status,country,countryCode,city,isp,query HTTP/1.1\\r\\nHost: ip-api.com\\r\\nConnection: close\\r\\n\\r\\n'; sleep 4) | timeout 8 toybox nc -w 5 208.95.112.1 80 2>/dev/null ); case \"$r\" in *'{'*) printf '%s' \"$r\";; *) false;; esac; }",
                " || { r=$( (printf 'GET /json HTTP/1.1\\r\\nHost: ipinfo.io\\r\\nConnection: close\\r\\n\\r\\n'; sleep 4) | timeout 8 toybox nc -w 5 ipinfo.io 80 2>/dev/null ); case \"$r\" in *'{'*) printf '%s' \"$r\";; *) false;; esac; }",
                " || { r=$( (printf 'GET /json/?fields=status,country,countryCode,city,isp,query HTTP/1.1\\r\\nHost: ip-api.com\\r\\nConnection: close\\r\\n\\r\\n'; sleep 4) | timeout 8 toybox nc -w 5 ip-api.com 80 2>/dev/null ); case \"$r\" in *'{'*) printf '%s' \"$r\";; *) false;; esac; }"
            ).into(),
            #[cfg(feature = "eframe")]
            "public_ip_proxy" => {
                let endpoint = params.as_str().filter(|v| crate::network_profile::valid_endpoint(v)).ok_or(FAILED)?;
                format!("exec:curl -q -fsS --max-time 6 --max-filesize 16384 --noproxy '' --proxy http://{endpoint} https://api.country.is")
            }
            "power" => "exec:dumpsys power".into(),
            "focus" => "exec:dumpsys window displays".into(),
            "env_info" => "exec:echo tz=$(getprop persist.sys.timezone); echo loc=$(getprop persist.sys.locale); echo rloc=$(getprop ro.product.locale); echo fmt=$(settings get system time_12_24)".into(),
            "key_apps" => "exec:pm list packages --user 0".into(),
            "hardware" => "exec:pm list features".into(),
            "battery" => "exec:dumpsys battery".into(),
            "frame" => "exec:screencap -p".into(),
            "installed_app" => {
                let name = params["package"]
                    .as_str()
                    .filter(|n| valid_package(n))
                    .ok_or(FAILED)?;
                format!("exec:pm list packages --user 0 {name}")
            }
            _ => return Err(FAILED),
        };
        let timeout_secs = if matches!(step, "public_ip" | "public_ip_proxy") {
            30
        } else {
            5
        };
        self.execute_timeout(&service, step == "frame", session, timeout_secs)
    }
    #[cfg(feature = "eframe")]
    pub(crate) fn settings_visible(&self, session: &Session) -> Probe<()> {
        session.check()?;
        let focus = self.read("focus", &Value::Null)?;
        session.check()?;
        if settings_focused(&focus) {
            Ok(())
        } else {
            Err("INPUT_OUTCOME_UNKNOWN")
        }
    }
    #[cfg(feature = "eframe")]
    pub fn manual(
        &self,
        action: Manual,
        directory: &std::path::Path,
        session: &Session,
    ) -> Probe<()> {
        let command = action.command()?;
        session.check()?;
        let lease =
            super::input::claim(directory, self.serial).map_err(|_| "INPUT_BUSY_OR_PENDING")?;
        self.manual_claimed(command, &lease, session)
    }
    pub fn check_transport(&self) -> Probe<()> {
        self.check()
    }
    pub fn shell_timeout(
        &self,
        cmd: &str,
        timeout_secs: u64,
        session: Option<&Session>,
    ) -> Probe<Vec<u8>> {
        self.execute_timeout(&format!("exec:{cmd}"), false, session, timeout_secs)
    }
    pub(crate) fn shell_quote(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len() + 2);
        out.push('\'');
        for ch in raw.chars() {
            if ch == '\'' {
                out.push_str("'\\''");
            } else {
                out.push(ch);
            }
        }
        out.push('\'');
        out
    }
    #[cfg(feature = "eframe")]
    pub(crate) fn leased_shell(
        &self,
        action: &str,
        command: &str,
        timeout_secs: u64,
        lease: &crate::input::Lease,
        session: &Session,
    ) -> Probe<()> {
        self.leased_shell_checked(
            action,
            command.to_owned(),
            timeout_secs,
            false,
            None,
            lease,
            session,
        )
    }
    #[cfg(feature = "eframe")]
    pub(crate) fn leased_shell_app(
        &self,
        action: &str,
        command: &str,
        timeout_secs: u64,
        expected_package: Option<&str>,
        lease: &crate::input::Lease,
        session: &Session,
    ) -> Probe<()> {
        self.leased_shell_checked(
            action,
            command.to_owned(),
            timeout_secs,
            false,
            expected_package,
            lease,
            session,
        )
    }
    #[cfg(feature = "eframe")]
    fn manual_claimed(
        &self,
        (kind, command): (&'static str, String),
        lease: &crate::input::Lease,
        session: &Session,
    ) -> Probe<()> {
        self.leased_shell_checked(kind, command, 5, kind == "send_vless", None, lease, session)
    }
    #[cfg(feature = "eframe")]
    #[allow(clippy::too_many_arguments)]
    fn leased_shell_checked(
        &self,
        action: &str,
        command: String,
        timeout_secs: u64,
        require_status_ok: bool,
        expected_package: Option<&str>,
        lease: &crate::input::Lease,
        session: &Session,
    ) -> Probe<()> {
        let command = zeroize::Zeroizing::new(command);
        self.check()?;
        session.check()?;
        let id = lease.begin(action).map_err(|_| "INPUT_JOURNAL_FAILED")?;
        let ok = self
            .execute_timeout(
                &format!("exec:{} && echo DROIDHUB_OK", command.as_str()),
                false,
                Some(session),
                timeout_secs,
            )
            .is_ok_and(|result| {
                result.trim_ascii().ends_with(b"DROIDHUB_OK")
                    && (!require_status_ok
                        || result
                            .split(|b| *b == b'\n')
                            .any(|line| line.trim_ascii() == b"Status: ok"))
            });
        if (!ok || session.check().is_err())
            && !expected_package.is_some_and(|pkg| {
                session.check().is_ok()
                    && self
                        .shell_timeout("dumpsys window displays", 5, Some(session))
                        .is_ok_and(|raw| {
                            let text = String::from_utf8_lossy(&raw);
                            let needle = format!("{pkg}/");
                            text.lines().any(|line| {
                                (line.contains("mCurrentFocus=") || line.contains("mFocusedApp="))
                                    && line.contains(&needle)
                            })
                        })
            })
        {
            return Err("INPUT_OUTCOME_UNKNOWN");
        }
        lease
            .finish(&id, "confirmed")
            .map_err(|_| "INPUT_OUTCOME_UNKNOWN")
    }
    pub fn video_stream(&self, session: &Session) -> Probe<TcpStream> {
        self.screenrecord(session, false)
    }
    pub fn tile_stream(&self, session: &Session) -> Probe<TcpStream> {
        self.screenrecord(session, true)
    }
    fn screenrecord(&self, session: &Session, tile: bool) -> Probe<TcpStream> {
        self.check()?;
        let mut stream = connect(self.addr)?;
        select(
            &mut stream,
            &format!("host:transport-id:{}", self.transport),
        )?;
        session.check()?;
        select(
            &mut stream,
            if tile {
                "exec:screenrecord --output-format=h264 --bit-rate 2500000 --time-limit 180 -"
            } else {
                "exec:screenrecord --output-format=h264 --bit-rate 6000000 --time-limit 180 -"
            },
        )?;
        stream.set_read_timeout(None).map_err(code)?;
        session.check()?;
        Ok(stream)
    }
    pub(crate) fn execute(
        &self,
        service: &str,
        frame: bool,
        session: Option<&Session>,
    ) -> Probe<Vec<u8>> {
        self.execute_timeout(service, frame, session, 5)
    }
    pub(crate) fn execute_timeout(
        &self,
        service: &str,
        frame: bool,
        session: Option<&Session>,
        timeout_secs: u64,
    ) -> Probe<Vec<u8>> {
        self.check()?;
        let mut stream = connect(self.addr)?;
        select(
            &mut stream,
            &format!("host:transport-id:{}", self.transport),
        )?;
        if let Some(session) = session {
            session.check()?;
        }
        select(&mut stream, service)?;
        let limit = if frame { 32 * 1024 * 1024 } else { 1024 * 1024 };
        let deadline = Instant::now() + Duration::from_secs(timeout_secs.clamp(5, 120));
        let mut bytes = Vec::new();
        let mut buf = [0; 16384];
        loop {
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                return Err("TIMEOUT");
            }
            stream.set_read_timeout(Some(remain)).map_err(code)?;
            let n = stream.read(&mut buf).map_err(code)?;
            if n == 0 {
                break;
            }
            if bytes.len() + n > limit {
                return Err(FAILED);
            }
            bytes.extend_from_slice(&buf[..n]);
        }
        self.check()?;
        Ok(bytes)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_shell_syntax() {
        assert!(valid_package("com.android.settings"));
        for s in ["a", "a..b", "ab.1", "com.x;date", "com.x\n", "com.x y"] {
            assert!(!valid_package(s));
        }
    }
    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(Device::shell_quote("abc"), "'abc'");
        assert_eq!(Device::shell_quote("a'b"), "'a'\\''b'");
        assert_eq!(Device::shell_quote("p@ss word!"), "'p@ss word!'");
    }
    #[cfg(not(windows))]
    #[test]
    fn addressed_read_checks_before_and_after() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for action in [
                "host:devices-l",
                "host-transport-id:7:get-serialno",
                "host:transport-id:7",
                "host:devices-l",
                "host-transport-id:7:get-serialno",
            ] {
                let mut socket = listener.accept().unwrap().0;
                let check = |s: &mut TcpStream, expected: &str| {
                    let mut data = vec![0; 4 + expected.len()];
                    s.read_exact(&mut data).unwrap();
                    assert_eq!(data, format!("{:04x}{expected}", expected.len()).as_bytes());
                };
                check(&mut socket, action);
                if action == "host:transport-id:7" {
                    socket.write_all(b"OKAY").unwrap();
                    check(&mut socket, "exec:dumpsys battery");
                    socket.write_all(b"OKAYlevel: 75\n").unwrap();
                } else {
                    let reply = if action == "host:devices-l" {
                        "A device usb:1 transport_id:7"
                    } else {
                        "A"
                    };
                    socket
                        .write_all(format!("OKAY{:04x}{reply}", reply.len()).as_bytes())
                        .unwrap();
                }
            }
        });
        let device = Device {
            addr,
            serial: "A",
            transport: "7",
        };
        assert_eq!(
            device.read("battery", &Value::Null).unwrap(),
            b"level: 75\n"
        );
        server.join().unwrap();
    }
}

/// Keep a subscription to the exact local ADB server. A new inventory or EOF
/// invalidates an input confirmation, even when transport IDs are recycled.
pub struct Session(TcpStream);
impl Session {
    pub fn open() -> Probe<Self> {
        let mut socket = connect(crate::adb_addr())?;
        super::request(&mut socket, "host:track-devices-l").map_err(code)?;
        socket.set_nonblocking(true).map_err(code)?;
        Ok(Self(socket))
    }
    pub fn check(&self) -> Probe<()> {
        match self.0.peek(&mut [0u8; 1]) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            _ => Err(CHANGED),
        }
    }
}
#[test]
fn connection_eof_invalidates_guard() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = connect(l.local_addr().unwrap()).unwrap();
    let peer = l.accept().unwrap().0;
    socket.set_nonblocking(true).unwrap();
    let session = Session(socket);
    assert!(session.check().is_ok());
    drop(peer);
    let deadline = Instant::now() + Duration::from_secs(2);
    while session.check().is_ok() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[cfg(all(test, feature = "eframe"))]
#[test]
fn disconnected_frame_and_invalid_key_do_not_create_intents() {
    let dir = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut stream = connect(listener.local_addr().unwrap()).unwrap();
    let mut peer = listener.accept().unwrap().0;
    peer.write_all(b"changed").unwrap();
    let mut first = [0];
    stream.read_exact(&mut first).unwrap();
    drop(peer);
    let session = Session(stream);
    let device = Device::new("A", "7");
    assert_eq!(
        device.manual(Manual::Key(99), dir.path(), &session),
        Err("INVALID_KEY")
    );
    assert_eq!(
        device.manual(Manual::Key(4), dir.path(), &session),
        Err(CHANGED)
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[cfg(feature = "eframe")]
pub enum Manual {
    Key(u8),
    Text(String),
    Open(String),
    BrowserProbe(String),
    Vless(zeroize::Zeroizing<String>),
    OpenIn(String, String, u32),
    Launch(String),
    Tap(u32, u32),
    Swipe(u32, u32, u32, u32, u32),
}
#[cfg(feature = "eframe")]
pub fn valid_text(text: &str) -> bool {
    (1..=512).contains(&text.len())
        && !text.contains("%s")
        && text
            .bytes()
            .all(|c| c == b' ' || c.is_ascii_graphic() && c != 39)
}
#[cfg(feature = "eframe")]
pub fn checked_url(raw: &str) -> Probe<url::Url> {
    if raw.len() > 2048 || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("INVALID_URL");
    }
    let url = url::Url::parse(raw).map_err(|_| "INVALID_URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.as_str().contains(char::from(39))
    {
        return Err("INVALID_URL");
    }
    Ok(url)
}
#[cfg(feature = "eframe")]
impl Manual {
    fn command(self) -> Probe<(&'static str, String)> {
        match self {
            Self::Key(k) if matches!(k, 3 | 4 | 187 | 26 | 24 | 25 | 66) => {
                Ok(("keyevent", format!("input keyevent {k}")))
            }
            Self::Key(_) => Err("INVALID_KEY"),
            Self::Tap(x, y) if x < 24000 && y < 24000 => Ok(("tap", format!("input tap {x} {y}"))),
            Self::Swipe(x, y, to_x, to_y, ms)
                if [x, y, to_x, to_y].into_iter().all(|v| v < 24000)
                    && (50..=2000).contains(&ms) =>
            {
                Ok(("swipe", format!("input swipe {x} {y} {to_x} {to_y} {ms}")))
            }
            Self::Swipe(..) | Self::Tap(..) => Err("INVALID_POSITION"),
            Self::Text(text) => {
                if !valid_text(&text) {
                    return Err("INVALID_TEXT");
                }
                Ok(("text", format!("input text '{}'", text.replace(' ', "%s"))))
            }
            Self::Launch(package) if valid_package(&package) => {
                let intent =
                    "am start -a android.intent.action.MAIN -c android.intent.category.LAUNCHER";
                Ok(("open_app", format!("{intent} -p {package}")))
            }
            Self::Launch(_) => Err("INVALID_PACKAGE"),
            Self::Vless(raw) => {
                let uri = url::Url::parse(&raw).map_err(|_| "INVALID_VLESS")?;
                if !raw.starts_with("vless://")
                    || raw.len() > 8192
                    || raw.contains(char::from(39))
                    || raw.chars().any(char::is_control)
                    || uri.username().is_empty()
                    || uri.host_str().is_none()
                    || uri.port().unwrap_or_default() == 0
                {
                    return Err("INVALID_VLESS");
                }
                Ok(("send_vless",format!("am start -W -a android.intent.action.SEND -t text/plain --es android.intent.extra.TEXT '{}' -p {}",raw.as_str(),crate::network_profile::V2BOX)))
            }
            Self::BrowserProbe(raw) => {
                let url = checked_url(&raw)?;
                let token = url.path().strip_prefix("/probe/").ok_or("INVALID_URL")?;
                if url.scheme() != "https"
                    || url.query().is_some()
                    || url.fragment().is_some()
                    || token.len() != 48
                    || !token
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err("INVALID_URL");
                }
                Ok(("open_url",format!("am start -W -a android.intent.action.VIEW -c android.intent.category.BROWSABLE -d '{url}'")))
            }
            Self::Open(raw) => Self::OpenIn(raw, String::new(), 0).command(),
            Self::OpenIn(raw, package, user) => {
                let url = checked_url(&raw)?;
                if !package.is_empty() && !valid_package(&package) {
                    return Err("INVALID_PACKAGE");
                }
                let target = if package.is_empty() {
                    String::new()
                } else {
                    format!(" -p {package}")
                };
                let profile = if user == 0 {
                    String::new()
                } else {
                    format!(" --user {user}")
                };
                Ok((
                    "open_url",
                    format!("am start{profile} -a android.intent.action.VIEW -d '{url}'{target}"),
                ))
            }
        }
    }
}
#[cfg(all(test, feature = "eframe"))]
#[test]
fn manual_input_validation() {
    assert_eq!(
        Manual::Text("one two".into()).command().unwrap().1,
        "input text 'one%stwo'"
    );
    for s in [
        "a'b", "a
", "%s", "",
    ] {
        assert!(Manual::Text(s.into()).command().is_err())
    }
    for s in [
        "file:///tmp",
        "https://user:pass@example.org",
        "javascript:foo",
        "https://example.org/a'b",
    ] {
        assert!(Manual::Open(s.into()).command().is_err())
    }
    assert!(Manual::Open("https://example.org/?a=1&b=2".into())
        .command()
        .is_ok());
    assert!(Manual::Tap(24000, 0).command().is_err());
}

#[cfg(all(test, feature = "eframe"))]
#[test]
fn swipe_bounds() {
    assert_eq!(
        Manual::Swipe(1, 2, 3, 4, 300).command().unwrap().1,
        "input swipe 1 2 3 4 300"
    );
    assert!(Manual::Swipe(0, 0, 24000, 0, 300).command().is_err());
    assert!(Manual::Swipe(0, 0, 10, 20, 2001).command().is_err());
}

#[cfg(all(test, not(windows)))]
#[test]
fn video_uses_verified_transport_and_distinct_bitrates() {
    use std::net::TcpListener;
    for tile in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let subscriber = connect(addr).unwrap();
        let (_tracker, _) = listener.accept().unwrap();
        subscriber.set_nonblocking(true).unwrap();
        let session = Session(subscriber);
        let fake = std::thread::spawn(move || {
            for (service, reply) in [
                ("host:devices-l", "A device usb:1 transport_id:7"),
                ("host-transport-id:7:get-serialno", "A"),
                ("host:transport-id:7", ""),
            ] {
                let mut socket = listener.accept().unwrap().0;
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let receive = |socket: &mut TcpStream| {
                    let mut size = [0; 4];
                    socket.read_exact(&mut size).unwrap();
                    let n = usize::from_str_radix(std::str::from_utf8(&size).unwrap(), 16).unwrap();
                    let mut bytes = vec![0; n];
                    socket.read_exact(&mut bytes).unwrap();
                    String::from_utf8(bytes).unwrap()
                };
                assert_eq!(receive(&mut socket), service);
                if !reply.is_empty() {
                    write!(socket, "OKAY{:04x}{reply}", reply.len()).unwrap();
                } else {
                    socket.write_all(b"OKAY").unwrap();
                    let rate = if tile { 2500000 } else { 6000000 };
                    assert_eq!(receive(&mut socket),format!("exec:screenrecord --output-format=h264 --bit-rate {rate} --time-limit 180 -"));
                    socket.write_all(b"OKAY\x00\x00\x01").unwrap();
                }
            }
        });
        let device = Device {
            addr,
            serial: "A",
            transport: "7",
        };
        let mut video = if tile {
            device.tile_stream(&session)
        } else {
            device.video_stream(&session)
        }
        .unwrap();
        let mut bytes = [0; 3];
        video.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [0, 0, 1]);
        fake.join().unwrap();
    }
}

#[cfg(all(test, feature = "eframe"))]
#[test]
fn launcher_accepts_only_a_package_name() {
    assert_eq!(Manual::Launch("com.android.settings".into()).command().unwrap(),("open_app","am start -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -p com.android.settings".into()));
    for invalid in [
        "",
        "com.test -p other.name",
        "com.demo;id",
        "/bad.app",
        "com.bad/Activity",
        "com.bad\n",
    ] {
        assert!(Manual::Launch(invalid.into()).command().is_err());
    }
}

#[cfg(all(test, feature = "eframe"))]
#[test]
fn explicit_url_target_is_validated() {
    let url = "https://example.org/a?x=1&b=2";
    assert_eq!(
        Manual::OpenIn(url.into(), "com.example.browser".into(), 10)
            .command()
            .unwrap()
            .1,
        format!(
            "am start --user 10 -a android.intent.action.VIEW -d '{url}' -p com.example.browser"
        )
    );
    assert!(Manual::OpenIn(url.into(), "bad;app".into(), 0)
        .command()
        .is_err());
    assert_eq!(
        Manual::OpenIn(url.into(), String::new(), 0).command(),
        Manual::Open(url.into()).command()
    );
}

#[cfg(feature = "eframe")]
fn settings_focused(raw: &[u8]) -> bool {
    package_focused(raw, "com.android.settings")
}
#[cfg(feature = "eframe")]
fn package_focused(raw: &[u8], package: &str) -> bool {
    let Ok(focus) = std::str::from_utf8(raw) else {
        return false;
    };
    focus
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("mCurrentFocus="))
        .any(|value| {
            value.split_whitespace().any(|part| {
                part.strip_prefix(package)
                    .and_then(|part| part.strip_prefix('/'))
                    .is_some_and(|activity| !activity.trim_end_matches('}').is_empty())
            })
        })
}
#[cfg(all(test, feature = "eframe"))]
#[test]
fn settings_checks_only_the_current_focus() {
    assert!(settings_focused(
        b"  mCurrentFocus=Window{abc u0 com.android.settings/.Settings}"
    ));
    for row in [
        "mFocusedApp=Window{abc u0 com.android.settings/.Settings}",
        "mCurrentFocus=Window{abc u0 other.com.android.settings/.Settings}",
        "mCurrentFocus=Window{abc u0 com.android.settings/}",
        "mCurrentFocus=null\n com.android.settings/.Settings",
        "old_mCurrentFocus= com.android.settings/.Settings",
    ] {
        assert!(!settings_focused(row.as_bytes()))
    }
}

#[cfg(all(test, feature = "eframe"))]
#[test]
fn browser_probe_never_passes_a_result_key() {
    let url = format!("https://example.test/probe/{}", "a".repeat(48));
    let (kind, cmd) = Manual::BrowserProbe(url.clone()).command().unwrap();
    assert_eq!(kind, "open_url");
    assert!(cmd.contains("android.intent.category.BROWSABLE"));
    for bad in [
        format!("{url}#secret"),
        format!("{url}?secret"),
        url.replace("probe", "result"),
        url.replace("https:", "http:"),
    ] {
        assert!(Manual::BrowserProbe(bad).command().is_err());
    }
}

#[cfg(all(test, feature = "eframe"))]
#[test]
fn vless_is_sent_only_to_v2box_as_a_single_argument() {
    let command = |s: &str| Manual::Vless(zeroize::Zeroizing::new(s.to_owned())).command();
    let (kind, cmd) = command("vless://id@host:443?a=1&b=2#Home").unwrap();
    assert_eq!(kind, "send_vless");
    assert!(cmd.ends_with("'vless://id@host:443?a=1&b=2#Home' -p dev.hexasoftware.v2box"));
    for v in [
        "https://example.org",
        "vless://host:80",
        "vless://id@host:80#'",
        "vless://id@host:80\n",
    ] {
        assert_eq!(command(v), Err("INVALID_VLESS"));
    }
}

#[cfg(feature = "eframe")]
#[path = "v2box.rs"]
mod v2box;

#[cfg(feature = "eframe")]
pub mod inspector;
