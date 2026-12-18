//! One-shot HTTPS endpoint. Only the peer of the accepted TLS socket is observed.
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    ServerConfig, ServerConnection, StreamOwned,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    io::{self, Read, Write},
    net::{IpAddr, TcpListener, TcpStream},
    path::PathBuf,
    process::ExitCode,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime},
};
use subtle::ConstantTimeEq;

type Result<T> = std::result::Result<T, &'static str>;
const INVALID:&str="Укажите --origin https://HOST[:PORT] --certificate CERT.pem --key KEY.pem [--listen IP] [--port PORT] [--ttl 1..600] [--desktop]";
const TLS: &str = "Проверьте сертификат и закрытый ключ TLS.";
struct Config {
    origin: String,
    listen: IpAddr,
    port: u16,
    ttl: Duration,
    desktop: bool,
    cert: PathBuf,
    key: PathBuf,
}
fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Config> {
    let mut flags = BTreeMap::new();
    let mut desktop = false;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--desktop") if !desktop => desktop = true,
            Some("--origin" | "--listen" | "--port" | "--ttl" | "--certificate" | "--key") => {
                let value = args.next().ok_or(INVALID)?;
                if value.is_empty() || flags.insert(flag, value).is_some() {
                    return Err(INVALID);
                }
            }
            _ => return Err(INVALID),
        }
    }
    let take = |key: &str| flags.get(std::ffi::OsStr::new(key)).cloned();
    let field = |key: &str, default: &str| {
        take(key)
            .unwrap_or_else(|| OsString::from(default))
            .into_string()
            .map_err(|_| INVALID)
    };
    let origin = field("--origin", "")?;
    let authority = origin.strip_prefix("https://").ok_or(INVALID)?;
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if !authority.bytes().all(|c| c.is_ascii_graphic())
        || authority.contains(['@', '/', '?', '#', '\\', '%'])
        || authority.ends_with(':')
    {
        return Err(INVALID);
    }
    let url = url::Url::parse(&origin).map_err(|_| INVALID)?;
    if url.host().is_none() || url.port() == Some(0) {
        return Err(INVALID);
    }
    let port = field("--port", "8443")?
        .parse::<u16>()
        .map_err(|_| INVALID)?;
    let ttl = field("--ttl", "90")?.parse::<f64>().map_err(|_| INVALID)?;
    if port == 0 || !(1.0..=600.0).contains(&ttl) {
        return Err(INVALID);
    }
    Ok(Config {
        origin: url.origin().ascii_serialization(),
        listen: field("--listen", "127.0.0.1")?
            .parse()
            .map_err(|_| INVALID)?,
        port,
        ttl: Duration::from_secs_f64(ttl),
        desktop,
        cert: take("--certificate").ok_or(INVALID)?.into(),
        key: take("--key").ok_or(INVALID)?.into(),
    })
}

struct Probe {
    nonce: String,
    key: String,
    desktop: bool,
    claimed: bool,
    observed: Option<Value>,
    deadline: Instant,
}
fn token() -> Result<String> {
    let mut data = [0; 24];
    getrandom::fill(&mut data).map_err(|_| "Недоступен генератор случайных чисел.")?;
    Ok(data.iter().map(|b| format!("{b:02x}")).collect())
}
type Reply = (u16, Value);
impl Probe {
    fn new(desktop: bool, ttl: Duration) -> Result<Self> {
        let nonce = token()?;
        let mut key = token()?;
        while key == nonce {
            key = token()?;
        }
        Ok(Self {
            nonce,
            key,
            desktop,
            claimed: false,
            observed: None,
            deadline: Instant::now() + ttl,
        })
    }
    fn reply(&mut self, method: &str, path: &str, ip: IpAddr, now: Instant) -> Reply {
        let live = now < self.deadline;
        if self.desktop
            && path
                .as_bytes()
                .ct_eq(format!("/result/{}", self.key).as_bytes())
                .into()
        {
            if method == "POST" {
                if self.claimed || !live {
                    return (409, json!({"error":"conflict"}));
                }
                self.claimed = true;
            }
            if matches!(method, "POST" | "GET") {
                let mut answer =
                    json!({"probe":self.nonce,"state":if live{"pending"}else{"expired"}});
                if let Some(record) = &self.observed {
                    answer = record.clone();
                    answer["probe"] = self.nonce.clone().into();
                    answer["state"] = "observed".into();
                }
                return (200, answer);
            }
        }
        if method == "GET"
            && live
            && (!self.desktop || self.claimed)
            && self.observed.is_none()
            && bool::from(
                path.as_bytes()
                    .ct_eq(format!("/probe/{}", self.nonce).as_bytes()),
            )
        {
            let timestamp: chrono::DateTime<chrono::Utc> = SystemTime::now().into();
            self.observed = Some(
                json!({"source_ip":ip.to_string(),"scope":"one_time_https_request","observed_at":timestamp.to_rfc3339()}),
            );
            return (200, json!("Запрос получен. Вернитесь в DroidHub."));
        }
        (404, json!("Проверка недоступна."))
    }
}
fn handle(
    socket: TcpStream,
    config: Arc<ServerConfig>,
    state: Arc<Mutex<Probe>>,
) -> io::Result<()> {
    let ip = socket.peer_addr()?.ip();
    socket.set_write_timeout(Some(Duration::from_secs(4)))?;
    let mut tls = StreamOwned::new(
        ServerConnection::new(config).map_err(io::Error::other)?,
        socket,
    );
    let end = Instant::now() + Duration::from_secs(4);
    let mut buf = [0; 8192];
    let mut used = 0;
    let (code, data) = loop {
        let left = end
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        tls.sock.set_read_timeout(Some(left))?;
        let n = tls.read(&mut buf[used..])?;
        if n == 0 {
            return Ok(());
        }
        used += n;
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut req = httparse::Request::new(&mut headers);
        if req
            .parse(&buf[..used])
            .map_err(io::Error::other)?
            .is_complete()
        {
            if req.headers.iter().any(|h| {
                h.name.eq_ignore_ascii_case("transfer-encoding")
                    || (h.name.eq_ignore_ascii_case("content-length") && h.value != b"0")
            }) {
                return Ok(());
            }
            break state.lock().unwrap().reply(
                req.method.unwrap_or(""),
                req.path.unwrap_or(""),
                ip,
                Instant::now(),
            );
        }
        if used == buf.len() {
            return Ok(());
        }
    };
    let (mime, body) = match data {
        Value::String(s) => ("text/plain; charset=utf-8", s),
        v => ("application/json", v.to_string()),
    };
    let reason = match code {
        200 => "OK",
        409 => "Conflict",
        _ => "Not Found",
    };
    write!(tls,"HTTP/1.1 {code} {reason}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n{body}",body.len())?;
    tls.conn.send_close_notify();
    tls.flush()
}

fn run(c: Config) -> Result<bool> {
    let certs = CertificateDer::pem_file_iter(&c.cert)
        .map_err(|_| TLS)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| TLS)?;
    let key = PrivateKeyDer::from_pem_file(&c.key).map_err(|_| TLS)?;
    let tls = Arc::new(
        ServerConfig::builder_with_provider(rustls::crypto::aws_lc_rs::default_provider().into())
            .with_safe_default_protocol_versions()
            .map_err(|_| TLS)?
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|_| TLS)?,
    );
    let listen_error = "Не удалось открыть HTTPS-точку. Проверьте адрес и порт.";
    let listener = TcpListener::bind((c.listen, c.port)).map_err(|_| listen_error)?;
    listener.set_nonblocking(true).map_err(|_| listen_error)?;
    let probe = Probe::new(c.desktop, c.ttl)?;
    let deadline = probe.deadline + Duration::from_secs(if c.desktop { 2 } else { 0 });
    print!("{}/probe/{}", c.origin, probe.nonce);
    if c.desktop {
        print!("#{}", probe.key);
    }
    println!();
    io::stdout().flush().map_err(|_| listen_error)?;
    let state = Arc::new(Mutex::new(probe));
    let mut jobs: Vec<thread::JoinHandle<()>> = Vec::new();
    while Instant::now() < deadline {
        jobs.retain(|job| !job.is_finished());
        if !c.desktop && state.lock().unwrap().observed.is_some() {
            break;
        }
        if jobs.len() < 16 {
            match listener.accept() {
                Ok((socket, _)) => {
                    let (server, shared) = (tls.clone(), state.clone());
                    let job = thread::Builder::new()
                        .spawn(move || {
                            let _ = handle(socket, server, shared);
                        })
                        .map_err(|_| listen_error)?;
                    jobs.push(job);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => return Err(listen_error),
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    drop(listener);
    let until = Instant::now() + Duration::from_millis(500);
    while jobs.iter().any(|j| !j.is_finished()) && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
    if c.desktop {
        return Ok(true);
    }
    if let Some(record) = &state.lock().unwrap().observed {
        println!("{record}");
        return Ok(true);
    }
    Ok(false)
}
fn main() -> ExitCode {
    match parse(env::args_os().skip(1)).and_then(run) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            eprintln!("Запрос не получен до окончания проверки.");
            ExitCode::FAILURE
        }
        Err(msg) => {
            eprintln!("{msg}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config(origin: &str, extra: &[&str]) -> Result<Config> {
        parse(
            ["--origin", origin, "--key", "key", "--certificate", "cert"]
                .into_iter()
                .chain(extra.iter().copied())
                .map(OsString::from),
        )
    }
    #[test]
    fn cli_boundaries() {
        let c = config("https://[::1]:9443/", &["--desktop", "--ttl", "1.5"]).unwrap();
        assert_eq!(c.origin, "https://[::1]:9443");
        assert!(c.desktop);
        assert!(c.listen.is_loopback());
        assert_eq!(c.port, 8443);
        assert_eq!(c.ttl, Duration::from_millis(1500));
        for bad in [
            "http://example.test",
            "https://example.test:0",
            "https://u@example.test",
            "https://example.test#key",
            "https://example.test/path",
            "https://example.test?",
            "https://example.test/..",
        ] {
            assert!(config(bad, &[]).is_err());
        }
        for flags in [
            ["--ttl", "NaN"],
            ["--ttl", "601"],
            ["--port", "0"],
            ["--port", "65536"],
            ["--desktop", "--desktop"],
            ["--listen", "not_an_ip"],
            ["--key", "duplicate"],
        ] {
            assert!(config("https://example.test", &flags).is_err());
        }
    }
    #[test]
    fn desktop_requires_claim_and_accepts_only_first_peer() {
        let mut p = Probe::new(true, Duration::from_secs(30)).unwrap();
        let now = Instant::now();
        let result = format!("/result/{}", p.key);
        let browser = format!("/probe/{}", p.nonce);
        let peer = "192.0.2.1".parse().unwrap();
        let other = "2001:db8::1".parse().unwrap();
        assert_ne!(p.nonce, p.key);
        assert_eq!(p.reply("GET", &browser, peer, now).0, 404);
        assert_eq!(p.reply("POST", "/result/bad", other, now).0, 404);
        assert_eq!(p.reply("POST", &result, other, now).1["state"], "pending");
        assert_eq!(p.reply("POST", &result, other, now).0, 409);
        assert_eq!(p.reply("GET", &browser, peer, now).0, 200);
        assert_eq!(p.reply("GET", &browser, other, now).0, 404);
        let v = p.reply("GET", &result, other, p.deadline).1;
        assert_eq!(v["state"], "observed");
        assert_eq!(v["source_ip"], "192.0.2.1");
        assert_eq!(v["probe"], p.nonce);
        assert!(!v.to_string().contains(&p.key));
    }
    #[test]
    fn expired_claim_and_plain_mode() {
        for desktop in [false, true] {
            let mut p = Probe::new(desktop, Duration::from_secs(30)).unwrap();
            let peer = "::1".parse().unwrap();
            let result = format!("/result/{}", p.key);
            let browser = format!("/probe/{}", p.nonce);
            if desktop {
                assert_eq!(p.reply("POST", &result, peer, p.deadline).0, 409);
                assert_eq!(
                    p.reply("GET", &result, peer, p.deadline).1["state"],
                    "expired"
                );
                assert_eq!(p.reply("GET", &browser, peer, p.deadline).0, 404);
            } else {
                assert_eq!(p.reply("GET", &result, peer, Instant::now()).0, 404);
                assert_eq!(p.reply("GET", &browser, peer, Instant::now()).0, 200);
                assert_eq!(p.observed.unwrap()["source_ip"], "::1");
            }
        }
    }
}
