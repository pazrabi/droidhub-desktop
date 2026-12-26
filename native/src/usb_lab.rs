//! Loopback fake ADB server for USB integration tests.
//!
//! The lab never talks to a real ADB server, a real device or the operating
//! system: every reply comes from in-memory fixtures. The server listens on
//! `127.0.0.1:0`, records the commands it accepted and is stopped and joined
//! from [`Drop`]. Every accepted socket has a read/write timeout, so a client
//! panic cannot leave a handler blocked forever.
//!
//! The public surface of the production code is untouched. Tests call
//! [`crate::with_test_adb`] so that `crate::scan(false)`, `Session::open` and
//! `Device::new` use this lab's address on the current thread only.

use serde_json::Value;
use std::{
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::Duration,
};

/// Bound for a single blocking read or write on an accepted socket.
const SOCKET_TIMEOUT: Duration = Duration::from_secs(2);
/// Poll interval for the non-blocking accept loop; only server-side work.
const ACCEPT_POLL: Duration = Duration::from_millis(2);
/// Largest service name accepted from a client.
const MAX_SERVICE_BYTES: usize = 4096;

const DEFAULT_BATTERY: &str = "Current Battery Service state:\n  AC powered: false\n  USB powered: true\n  status: 2\n  health: 2\n  level: 75\n  temperature: 295\n";
const DEFAULT_CONNECTIVITY: &str = "Active default network: 100\nCurrent Networks:\n  NetworkAgentInfo{network{100} nc{Transports: WIFI Capabilities: INTERNET&VALIDATED} lp{DnsAddresses: [ /1.1.1.1,/8.8.8.8 ] UsePrivateDns: true}}\nStatus:\n";
const DEFAULT_VERSION: &str = "14\n";

/// Same shape as `phone::tests::SAMPLE_BATTERY`, but hot and discharging.
const BATTERY_HOT_LOW: &str = "Current Battery Service state:\n  AC powered: false\n  USB powered: true\n  status: 3\n  health: 2\n  level: 10\n  temperature: 480\n";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Shared {
    world: Mutex<World>,
    changed: Condvar,
}

struct World {
    devices: String,
    revision: u64,
    stop: bool,
    drop_track_on_next_exec: bool,
    settings: Option<(bool, bool)>,
    v2box: Option<bool>,
    battery: String,
    connectivity: String,
    proxy: Option<String>,
    dns: Option<String>,
    packages: Option<String>,
    version: String,
    accepted: Vec<String>,
    rejected: Vec<String>,
}

/// Fake ADB server bound to a loopback port.
struct FakeAdb {
    addr: SocketAddr,
    shared: Arc<Shared>,
    accept: Option<JoinHandle<()>>,
    handlers: Arc<Mutex<Vec<JoinHandle<()>>>>,
    sockets: Arc<Mutex<Vec<TcpStream>>>,
    tracks: Arc<Mutex<Vec<TcpStream>>>,
}

impl FakeAdb {
    fn set_settings(&self, awake: bool, visible: bool) {
        lock(&self.shared.world).settings = Some((awake, visible));
    }
    fn new(devices: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener
            .set_nonblocking(true)
            .expect("non-blocking listener");
        let addr = listener.local_addr().expect("loopback address");
        let shared = Arc::new(Shared {
            world: Mutex::new(World {
                devices: devices.to_string(),
                revision: 0,
                stop: false,
                drop_track_on_next_exec: false,
                settings: None,
                v2box: None,
                battery: DEFAULT_BATTERY.to_string(),
                connectivity: DEFAULT_CONNECTIVITY.to_string(),
                proxy: None,
                dns: None,
                packages: None,
                version: DEFAULT_VERSION.to_string(),
                accepted: Vec::new(),
                rejected: Vec::new(),
            }),
            changed: Condvar::new(),
        });
        let handlers = Arc::new(Mutex::new(Vec::new()));
        let sockets = Arc::new(Mutex::new(Vec::new()));
        let tracks = Arc::new(Mutex::new(Vec::new()));
        let accept = {
            let shared = Arc::clone(&shared);
            let handlers = Arc::clone(&handlers);
            let sockets = Arc::clone(&sockets);
            let tracks = Arc::clone(&tracks);
            thread::spawn(move || accept_loop(listener, shared, handlers, sockets, tracks))
        };
        Self {
            addr,
            shared,
            accept: Some(accept),
            handlers,
            sockets,
            tracks,
        }
    }

    fn addr(&self) -> SocketAddr {
        self.addr
    }

    fn with_battery(self, battery: &str) -> Self {
        lock(&self.shared.world).battery = battery.to_string();
        self
    }

    /// Replace the inventory and notify every open `host:track-devices-l`
    /// subscription, exactly like a changed device list would.
    fn set_devices(&self, devices: &str) {
        {
            let mut world = lock(&self.shared.world);
            world.devices = devices.to_string();
            world.revision += 1;
        }
        self.shared.changed.notify_all();
    }

    /// Lose every tracking connection when the next `exec:` service arrives.
    ///
    /// The one-shot trigger is consumed before the exec reply is written, so a
    /// client that reads the reply and then checks its session always sees the
    /// invalidation.
    fn drop_track_on_next_exec(&self) {
        lock(&self.shared.world).drop_track_on_next_exec = true;
    }

    fn commands(&self) -> Vec<String> {
        lock(&self.shared.world).accepted.clone()
    }

    fn command_count(&self) -> usize {
        lock(&self.shared.world).accepted.len()
    }

    fn commands_since(&self, mark: usize) -> Vec<String> {
        let world = lock(&self.shared.world);
        world.accepted.get(mark..).unwrap_or(&[]).to_vec()
    }

    fn rejected(&self) -> Vec<String> {
        lock(&self.shared.world).rejected.clone()
    }
}

impl Drop for FakeAdb {
    fn drop(&mut self) {
        {
            let mut world = lock(&self.shared.world);
            world.stop = true;
        }
        self.shared.changed.notify_all();

        // Unblock handlers that are waiting for a client or writing to one.
        shutdown_all(&self.sockets);
        shutdown_all(&self.tracks);

        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }

        // The accept loop is gone, so the registries cannot grow any more.
        shutdown_all(&self.sockets);
        shutdown_all(&self.tracks);

        let handlers: Vec<JoinHandle<()>> = lock(&self.handlers).drain(..).collect();
        for handler in handlers {
            let _ = handler.join();
        }
    }
}

fn shutdown_all(sockets: &Mutex<Vec<TcpStream>>) {
    for socket in lock(sockets).iter() {
        let _ = socket.shutdown(Shutdown::Both);
    }
}

fn accept_loop(
    listener: TcpListener,
    shared: Arc<Shared>,
    handlers: Arc<Mutex<Vec<JoinHandle<()>>>>,
    sockets: Arc<Mutex<Vec<TcpStream>>>,
    tracks: Arc<Mutex<Vec<TcpStream>>>,
) {
    loop {
        if lock(&shared.world).stop {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                // Darwin inherits O_NONBLOCK from the listening socket.
                stream
                    .set_nonblocking(false)
                    .expect("blocking fake ADB connection");
                let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
                let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));
                if let Ok(clone) = stream.try_clone() {
                    lock(&sockets).push(clone);
                }
                let shared = Arc::clone(&shared);
                let tracks = Arc::clone(&tracks);
                let handler = thread::spawn(move || handle_connection(stream, shared, tracks));
                lock(&handlers).push(handler);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL);
            }
            Err(_) => break,
        }
    }
}

fn handle_connection(
    mut socket: TcpStream,
    shared: Arc<Shared>,
    tracks: Arc<Mutex<Vec<TcpStream>>>,
) {
    let Some(service) = read_service(&mut socket) else {
        return;
    };
    if service == "host:track-devices-l" {
        serve_track(socket, &shared, &tracks);
    } else {
        serve_request(socket, &shared, &tracks, service);
    }
}

fn serve_track(mut socket: TcpStream, shared: &Shared, tracks: &Mutex<Vec<TcpStream>>) {
    // Register before the first reply: an exec on another connection may
    // invalidate this subscription as soon as the client starts using it.
    if let Ok(clone) = socket.try_clone() {
        lock(tracks).push(clone);
    }
    record(shared, true, "host:track-devices-l");

    let (devices, mut seen) = {
        let world = lock(&shared.world);
        (world.devices.clone(), world.revision)
    };
    if write_framed(&mut socket, &devices).is_err() {
        return;
    }

    loop {
        let mut world = lock(&shared.world);
        while !world.stop && world.revision == seen {
            world = shared
                .changed
                .wait(world)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        if world.stop {
            return;
        }
        seen = world.revision;
        let devices = world.devices.clone();
        drop(world);
        if write_track_update(&mut socket, &devices).is_err() {
            return;
        }
    }
}

fn serve_request(
    mut socket: TcpStream,
    shared: &Shared,
    tracks: &Mutex<Vec<TcpStream>>,
    service: String,
) {
    if service == "host:devices-l" {
        record(shared, true, &service);
        let devices = lock(&shared.world).devices.clone();
        let _ = write_framed(&mut socket, &devices);
        return;
    }

    if let Some(id) = service
        .strip_prefix("host-transport-id:")
        .and_then(|rest| rest.strip_suffix(":get-serialno"))
    {
        if valid_transport(id) {
            let serial = {
                let world = lock(&shared.world);
                serial_for_transport(&world.devices, id)
            };
            if let Some(serial) = serial {
                record(shared, true, &service);
                let _ = write_framed(&mut socket, &serial);
                return;
            }
        }
        record(shared, false, &service);
        let _ = socket.write_all(b"FAIL0000");
        return;
    }

    if let Some(id) = service.strip_prefix("host:transport-id:") {
        let known = {
            let world = lock(&shared.world);
            has_transport(&world.devices, id)
        };
        if valid_transport(id) && known {
            record(shared, true, &service);
            if socket.write_all(b"OKAY").is_err() {
                return;
            }
            let Some(next) = read_service(&mut socket) else {
                return;
            };
            // Invalidate tracking before any exec reply reaches the client.
            maybe_drop_track(shared, tracks, &next);
            if let Some(body) = exec_body(shared, &next) {
                record(shared, true, &next);
                if socket.write_all(b"OKAY").is_err() {
                    return;
                }
                let _ = socket.write_all(body.as_bytes());
                // The cleanup registry retains another descriptor until Drop. Signal EOF explicitly.
                let _ = socket.shutdown(Shutdown::Write);
            } else {
                record(shared, false, &next);
                let _ = socket.write_all(b"FAIL0000");
            }
            return;
        }
        record(shared, false, &service);
        let _ = socket.write_all(b"FAIL0000");
        return;
    }

    record(shared, false, &service);
    let _ = socket.write_all(b"FAIL0000");
}

fn exec_body(shared: &Shared, service: &str) -> Option<String> {
    let mut world = lock(&shared.world);
    if let Some(connected) = world.v2box {
        match service {
            "exec:am start -W -a android.intent.action.SEND -t text/plain --es android.intent.extra.TEXT 'vless://test@host:443' -p dev.hexasoftware.v2box && echo DROIDHUB_OK" => return Some("Status: ok\nDROIDHUB_OK\n".into()),
            "exec:am start -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -p dev.hexasoftware.v2box && echo DROIDHUB_OK"=>return Some("DROIDHUB_OK\n".into()),
            "exec:dumpsys window displays"=>return Some("mCurrentFocus=Window{f00 u0 dev.hexasoftware.v2box/.MainActivity}".into()),
            "exec:input tap 60 60 && echo DROIDHUB_OK" if !connected=>{
                world.v2box=Some(true);
                return Some("DROIDHUB_OK\n".into());
            }
            s if s.starts_with("exec:umask 077; trap 'rm -f /data/local/tmp/droidhub-ui-") && s.contains("uiautomator dump ")=>{
                let text=if connected {"Connected"}else{"Disconnected"};
                return Some(format!(r#"<hierarchy><node package="dev.hexasoftware.v2box" resource-id="dev.hexasoftware.v2box:id/tv_status2" text="{text}"/><node package="dev.hexasoftware.v2box" resource-id="dev.hexasoftware.v2box:id/buttonConnect2" bounds="[10,30][110,90]"/></hierarchy>"#));
            }
            _=>()
        }
    }
    if let Some(value) = service.strip_prefix("exec:settings put global http_proxy ") {
        if !matches!(value, "office.example:8080" | ":0") {
            return None;
        }
        world.proxy = Some(value.to_string());
        return Some(String::new());
    }
    match service {
        "exec:settings get global private_dns_mode && settings get global private_dns_specifier" => world.dns.clone(),
        "exec:settings put global private_dns_mode off" => {
            let previous = world.dns.as_ref()?;
            if !previous.contains("blocked.example") {
                world.dns=Some(previous.replacen("hostname","off",1));
            }
            Some(String::new())
        }
        "exec:getprop persist.sys.timezone" => Some("Europe/Berlin".into()),
        "exec:settings get system system_locales" => Some("de-DE".into()),
        "exec:settings get system time_12_24" => Some("24".into()),
        "exec:for k in global_http_proxy_pac http_proxy global_http_proxy_host global_http_proxy_port global_http_proxy_exclusion_list private_dns_mode; do settings get global $k; done"=>Some(format!("null\n{}\nnull\nnull\nnull\nopportunistic\n",world.proxy.as_deref().unwrap_or(":0").trim())),
        s if s.starts_with("exec:curl -q -fsS") && s.contains("https://api.country.is") => Some(r#"{"ip":"203.0.113.8","country":"PL"}"#.into()),
        "exec:dumpsys power" => Some(
            if world.settings?.0 {
                "mWakefulness=Awake"
            } else {
                "mWakefulness=Asleep"
            }
            .into(),
        ),
        "exec:dumpsys window displays" => Some(
            if world.settings?.1 {
                "  mCurrentFocus=Window{f00 u0 com.android.settings/.Settings}"
            } else {
                "  mCurrentFocus=Window{f00 u0 com.example/.Home}"
            }
            .into(),
        ),
        "exec:am start -W -a android.settings.SETTINGS -p com.android.settings"
            if world.settings.is_some() =>
        {
            Some("Status: ok".into())
        }
        "exec:getprop ro.build.version.release" => Some(world.version.clone()),
        "exec:dumpsys battery" => Some(world.battery.clone()),
        "exec:dumpsys connectivity" => Some(world.connectivity.clone()),
        "exec:cmd wifi status" => Some("Wifi is connected to \"Lab\"\n".into()),
        "exec:settings get global http_proxy" => world.proxy.clone(),
        "exec:pm list packages --user 0 dev.hexasoftware.v2box" => world.packages.clone(),
        _ => None,
    }
}

fn maybe_drop_track(shared: &Shared, tracks: &Mutex<Vec<TcpStream>>, service: &str) {
    if !service.starts_with("exec:") {
        return;
    }
    let armed = {
        let mut world = lock(&shared.world);
        std::mem::replace(&mut world.drop_track_on_next_exec, false)
    };
    if armed {
        for socket in lock(tracks).iter() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

fn record(shared: &Shared, accepted: bool, service: &str) {
    let mut world = lock(&shared.world);
    if accepted {
        world.accepted.push(service.to_string());
    } else {
        world.rejected.push(service.to_string());
    }
}

fn read_service(socket: &mut TcpStream) -> Option<String> {
    let mut header = [0u8; 4];
    socket.read_exact(&mut header).ok()?;
    let size = usize::from_str_radix(std::str::from_utf8(&header).ok()?, 16).ok()?;
    if size > MAX_SERVICE_BYTES {
        return None;
    }
    let mut data = vec![0; size];
    socket.read_exact(&mut data).ok()?;
    String::from_utf8(data).ok()
}

fn write_framed(socket: &mut TcpStream, body: &str) -> io::Result<()> {
    let mut frame = Vec::with_capacity(8 + body.len());
    frame.extend_from_slice(format!("OKAY{:04x}", body.len()).as_bytes());
    frame.extend_from_slice(body.as_bytes());
    socket.write_all(&frame)
}

/// Track updates after the initial `OKAY` are bare length-prefixed frames.
fn write_track_update(socket: &mut TcpStream, body: &str) -> io::Result<()> {
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(format!("{:04x}", body.len()).as_bytes());
    frame.extend_from_slice(body.as_bytes());
    socket.write_all(&frame)
}

fn valid_transport(id: &str) -> bool {
    id.parse::<u64>()
        .is_ok_and(|number| number > 0 && number.to_string() == id)
}

fn has_transport(devices: &str, tid: &str) -> bool {
    devices.lines().any(|line| {
        line.split_whitespace()
            .any(|field| field.strip_prefix("transport_id:") == Some(tid))
    })
}

fn serial_for_transport(devices: &str, tid: &str) -> Option<String> {
    devices.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let serial = fields.next()?;
        let transport = fields.find_map(|field| field.strip_prefix("transport_id:"));
        (transport == Some(tid)).then(|| serial.to_string())
    })
}

#[test]
fn watchdog_reports_hot_low_battery_and_missing_second_device() {
    let fake = FakeAdb::new("SECRET-A-123 device usb:1 model:Pixel_8 transport_id:7")
        .with_battery(BATTERY_HOT_LOW);
    let dir = tempfile::tempdir().unwrap();
    let config = crate::watchdog::Config {
        devices: vec!["SECRET-A-123".into(), "SECRET-B-456".into()],
        poll_seconds: 30,
        min_battery: 15,
        max_temperature: 45,
    };

    let report = crate::with_test_adb(fake.addr(), || {
        crate::watchdog::check(
            &config,
            dir.path(),
            &std::sync::atomic::AtomicBool::new(false),
        )
    });

    assert_eq!(report["cancelled"], false);
    let devices = report["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2);

    assert_eq!(devices[0]["index"], 1);
    assert_eq!(devices[0]["level"], 10);
    assert_eq!(devices[0]["temperature_c"], 48.0);
    assert_eq!(devices[0]["charging"], false);
    assert_eq!(
        devices[0]["issues"],
        serde_json::json!(["BATTERY_OVERHEAT", "BATTERY_LOW"])
    );

    assert_eq!(devices[1]["index"], 2);
    assert_eq!(devices[1]["level"], Value::Null);
    assert_eq!(devices[1]["temperature_c"], Value::Null);
    assert_eq!(devices[1]["charging"], Value::Null);
    assert_eq!(
        devices[1]["issues"],
        serde_json::json!(["USB_DISCONNECTED"])
    );

    // The report must not echo serials, raw dumpsys output or fixture values.
    let text = report.to_string();
    assert!(!text.contains("SECRET"));
    for raw in [
        "Current Battery",
        "NetworkAgentInfo",
        "1.1.1.1",
        "usb:1",
        "transport_id",
        "480",
    ] {
        assert!(!text.contains(raw), "leaked {raw}");
    }

    let commands = fake.commands();
    assert!(commands.iter().any(|c| c == "exec:dumpsys battery"));
    assert!(commands.iter().any(|c| c == "exec:dumpsys connectivity"));
}

#[test]
fn diagnose_reconnect_reads_only_the_current_transport() {
    let fake = FakeAdb::new("A device usb:1 model:Pixel transport_id:7");
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let serials = vec!["A".to_string()];

    let mark = fake.command_count();
    let first = crate::with_test_adb(fake.addr(), || {
        crate::pilot_usb::diagnose(&db, "reconnect-1", &serials)
    });
    assert_eq!(first.unwrap(), "succeeded");
    let first_commands = fake.commands_since(mark);
    assert!(first_commands.iter().any(|c| c == "host:transport-id:7"));
    assert!(!first_commands.iter().any(|c| c == "host:transport-id:9"));

    fake.set_devices("");
    let mark = fake.command_count();
    let second = crate::with_test_adb(fake.addr(), || {
        crate::pilot_usb::diagnose(&db, "reconnect-2", &serials)
    });
    assert_eq!(second.unwrap(), "failed");
    let second_commands = fake.commands_since(mark);
    assert!(!second_commands.iter().any(|c| c.starts_with("exec:")));
    assert!(!second_commands
        .iter()
        .any(|c| c.starts_with("host:transport-id:")));

    fake.set_devices("A device usb:2 model:Pixel transport_id:9");
    let mark = fake.command_count();
    let third = crate::with_test_adb(fake.addr(), || {
        crate::pilot_usb::diagnose(&db, "reconnect-3", &serials)
    });
    assert_eq!(third.unwrap(), "succeeded");
    let third_commands = fake.commands_since(mark);
    assert!(third_commands.iter().any(|c| c == "host:transport-id:9"));
    assert!(!third_commands.iter().any(|c| c == "host:transport-id:7"));
    assert!(third_commands.iter().any(|c| c == "exec:dumpsys battery"));

    let stored = crate::compare::closed_db(&db).unwrap();
    for (id, status, code, safe_retry) in [
        ("reconnect-1", "succeeded", Value::Null, true),
        (
            "reconnect-2",
            "failed",
            serde_json::json!("USB_DISCONNECTED"),
            false,
        ),
        ("reconnect-3", "succeeded", Value::Null, true),
    ] {
        let run_status: String = stored
            .query_row("SELECT status FROM runs WHERE run_id=?1", [id], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(run_status, status);

        let raw: String = stored
            .query_row(
                "SELECT result FROM run_targets WHERE run_id=?1 AND device_id='A'",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        let result: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(result["status"], status);
        assert_eq!(result["code"], code);
        assert_eq!(result["safe_retry"], safe_retry);
    }
}

#[test]
fn lost_track_during_first_exec_invalidates_session_and_stops_run() {
    let fake = FakeAdb::new("A device usb:1 model:Pixel transport_id:7");
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");
    let serials = vec!["A".to_string()];

    fake.drop_track_on_next_exec();
    let mark = fake.command_count();
    let first = crate::with_test_adb(fake.addr(), || {
        crate::pilot_usb::diagnose(&db, "lost-1", &serials)
    });
    assert_eq!(first.unwrap(), "failed");
    let first_commands = fake.commands_since(mark);
    assert!(first_commands
        .iter()
        .any(|c| c == "exec:getprop ro.build.version.release"));
    assert!(!first_commands.iter().any(|c| c == "exec:dumpsys battery"));

    // The trigger is one-shot; a fresh session must complete normally.
    let mark = fake.command_count();
    let second = crate::with_test_adb(fake.addr(), || {
        crate::pilot_usb::diagnose(&db, "lost-2", &serials)
    });
    assert_eq!(second.unwrap(), "succeeded");
    let second_commands = fake.commands_since(mark);
    assert!(second_commands.iter().any(|c| c == "exec:dumpsys battery"));

    let stored = crate::compare::closed_db(&db).unwrap();
    let run_status: String = stored
        .query_row("SELECT status FROM runs WHERE run_id='lost-1'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(run_status, "failed");

    let raw: String = stored
        .query_row(
            "SELECT result FROM run_targets WHERE run_id='lost-1' AND device_id='A'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let result: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(result["status"], "failed");
    assert_eq!(result["code"], "USB_SESSION_CHANGED");
    assert_eq!(result["step"], "android_version");
    assert_eq!(result["last_ok_step"], "transport");
    assert_eq!(result["safe_retry"], false);

    let steps = result["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["id"], "transport");
    assert_eq!(steps[0]["status"], "succeeded");
    assert_eq!(steps[1]["id"], "android_version");
    assert_eq!(steps[1]["status"], "failed");
}

#[test]
fn duplicate_serial_is_rejected_without_any_exec() {
    let fake = FakeAdb::new(
        "A device usb:1 model:Pixel transport_id:7\nA device usb:2 model:Pixel transport_id:8",
    );
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("runs.sqlite3");

    let mark = fake.command_count();
    let status = crate::with_test_adb(fake.addr(), || {
        crate::pilot_usb::diagnose(&db, "duplicate-1", &["A".to_string()])
    });
    assert_eq!(status.unwrap(), "failed");

    let commands = fake.commands_since(mark);
    assert!(!commands.iter().any(|c| c.starts_with("exec:")));
    assert!(!commands.iter().any(|c| c.starts_with("host:transport-id:")));
    assert!(!commands.iter().any(|c| c.starts_with("host-transport-id:")));

    let stored = crate::compare::closed_db(&db).unwrap();
    let raw: String = stored
        .query_row(
            "SELECT result FROM run_targets WHERE run_id='duplicate-1' AND device_id='A'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let result: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(result["status"], "failed");
    assert_eq!(result["code"], "USB_SESSION_CHANGED");
    assert_eq!(result["safe_retry"], false);
}

#[test]
fn unknown_services_are_rejected_and_logged() {
    let fake = FakeAdb::new("A device usb:1 transport_id:7");

    let mut socket = TcpStream::connect(fake.addr()).unwrap();
    socket.set_read_timeout(Some(SOCKET_TIMEOUT)).unwrap();
    send_service(&mut socket, "host:reboot");
    let mut reply = [0u8; 4];
    socket.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"FAIL");
    assert_eq!(fake.rejected(), vec!["host:reboot".to_string()]);
    assert!(fake.commands().is_empty());

    let mut socket = TcpStream::connect(fake.addr()).unwrap();
    socket.set_read_timeout(Some(SOCKET_TIMEOUT)).unwrap();
    send_service(&mut socket, "host:transport-id:7");
    socket.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"OKAY");
    send_service(&mut socket, "exec:rm -rf /");
    socket.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"FAIL");
    assert!(fake
        .rejected()
        .iter()
        .any(|service| service == "exec:rm -rf /"));
    assert_eq!(fake.commands(), vec!["host:transport-id:7".to_string()]);
}

fn send_service(socket: &mut TcpStream, service: &str) {
    socket
        .write_all(format!("{:04x}{service}", service.len()).as_bytes())
        .unwrap();
}

#[test]
fn reconciliation_verifies_identity_without_replaying_input() {
    let lab = FakeAdb::new("A device usb:1 transport_id:9");
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("device-input");
    let id = crate::input::claim(&dir, "A")
        .unwrap()
        .begin("tap")
        .unwrap();
    let item = (id, "tap".to_string());
    crate::with_test_adb(lab.addr(), || {
        assert!(crate::input::reconcile_usb(&dir, "A", "7", &item).is_err());
        assert_eq!(
            crate::input::pending(&dir, "A").unwrap().as_ref(),
            Some(&item)
        );
        lab.set_devices("A device usb:1 transport_id:9\nA device usb:2 transport_id:11");
        assert!(crate::input::reconcile_usb(&dir, "A", "9", &item).is_err());
        lab.set_devices("A device usb:1 transport_id:9");
        crate::input::reconcile_usb(&dir, "A", "9", &item).unwrap();
        assert_eq!(crate::input::pending(&dir, "A").unwrap(), None);
    });
    assert!(lab
        .commands()
        .iter()
        .all(|s| s.starts_with("host:") || s.starts_with("host-transport-id:")));
    assert!(lab.rejected().is_empty());
}

#[test]
fn worker_handshake_persists_one_run_and_never_replays_commands() {
    let lab = FakeAdb::new("A device usb:1 transport_id:7");
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("native-runs.sqlite3");
    let request = serde_json::json!({"op":"start","instance":"native-usb","scenario":"readiness","version":"1.0.0","params":{"min_battery":20},"bindings":{"A":"7"},"cli_key":"job-1"});
    let run = |confirmation: &str| {
        let wire = format!("{request}\n{confirmation}\n");
        let mut output = vec![];
        let result = crate::with_test_adb(lab.addr(), || {
            crate::runner::worker(path.clone(), wire.as_bytes(), &mut output)
        });
        (result, String::from_utf8(output).unwrap())
    };
    let (aborted, response) = run("ABORT");
    assert!(aborted.is_err());
    assert_eq!(response, "READY\n");
    let db = crate::journal::Journal::open(&path).unwrap();
    assert!(db.previous_request(&request).unwrap().is_none());
    let (first, output) = run("GO");
    first.unwrap();
    let id = db.previous_request(&request).unwrap().unwrap();
    assert!(output.contains(&id));
    assert_eq!(db.status(&id).unwrap(), "succeeded");
    let mark = lab.command_count();
    let (again, output) = run("GO");
    again.unwrap();
    assert!(output.contains(&id) && output.contains("\"reused\":true"));
    assert!(lab
        .commands_since(mark)
        .iter()
        .all(|s| !s.starts_with("exec:")));
    lab.set_devices("A device usb:1 transport_id:9");
    let (stale, output) = run("GO");
    assert!(stale.is_err() && output.is_empty());
    assert_eq!(db.previous_request(&request).unwrap(), Some(id));
}

#[test]
fn command_plan_reads_inventory_only_on_explicit_snapshot() {
    let lab = FakeAdb::new("A device usb:1 transport_id:31\nB device usb:2 transport_id:42");
    let mut args: Vec<std::ffi::OsString> = ["--plan", "--device", "B", "--device", "A"]
        .into_iter()
        .map(Into::into)
        .collect();
    let plan = |args: &[_]| crate::with_test_adb(lab.addr(), || crate::commands::execute(args));
    assert_eq!(plan(&args).unwrap()["bindings"], serde_json::json!({}));
    assert_eq!(lab.command_count(), 0);
    args.push("--snapshot-usb".into());
    let ready = plan(&args).unwrap();
    assert_eq!(ready["bindings"], serde_json::json!({"B":"42","A":"31"}));
    assert_eq!(ready["devices"], serde_json::json!(["B", "A"]));
    lab.set_devices("A device usb:1 transport_id:31");
    assert_eq!(plan(&args).unwrap_err().0, 3);
    lab.set_devices("A device usb:1 transport_id:31\nB device usb:2 transport_id:31");
    assert_eq!(plan(&args).unwrap_err().0, 3);
    assert!(lab.commands().iter().all(|s| s == "host:devices-l"));
    assert!(lab.rejected().is_empty());
}

#[test]
fn scheduled_jobs_cannot_cross_the_manual_confirmation_boundary() {
    let lab = FakeAdb::new("A device usb:1 transport_id:7");
    crate::with_test_adb(lab.addr(), || {
        let mut req = serde_json::json!({"scenario":"full_diagnostics","params":{"min_battery":15,"check_control":true},"bindings":{"A":"7"},"version":"1.1.0"});
        let session = crate::usb::Session::open().unwrap();
        let mark = lab.command_count();
        assert!(crate::runner::scheduled(&req, session, || panic!()).is_err());
        assert_eq!(mark, lab.command_count());
        req["params"]["check_control"] = false.into();
        let session = crate::usb::Session::open().unwrap();
        let stopped = crate::runner::scheduled(&req, session, || false).unwrap_err();
        assert_eq!(stopped.to_string(), "Проверка отменена");
        assert!(lab.commands().iter().all(|cmd| !cmd.starts_with("exec:")));
    });
}

#[test]
fn scheduler_blocks_on_low_charge_and_overheat_before_dispatch() {
    let lab =
        FakeAdb::new("DEVICE_PRIVATE device usb:1 transport_id:7").with_battery(BATTERY_HOT_LOW);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("native-runs.sqlite3");
    let db = crate::scheduler::initialize(&path).unwrap();
    let config = crate::schedule::parse(
        br#"{"schedules":[{"id":"hot","serial":"DEVICE_PRIVATE","every_seconds":60}]}"#,
    )
    .unwrap();
    let report = crate::with_test_adb(lab.addr(), || {
        crate::scheduler::tick_at(
            &config,
            &db,
            &std::sync::atomic::AtomicBool::new(false),
            &path,
        )
    })
    .unwrap();
    assert_eq!(report["jobs"][0]["status"], "blocked");
    let row = &report["jobs"][0];
    assert_eq!(row["period"], "open");
    assert_eq!(row["device_index"], 1);
    assert!(row["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|code| code == "BATTERY_OVERHEAT"));
    assert!(!row.to_string().contains("DEVICE_PRIVATE"));
    assert!(!report.to_string().contains("DEVICE_PRIVATE"));
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM runs", [], |row| row
            .get::<_, usize>(0))
            .unwrap(),
        0
    );
    assert!(lab.commands().iter().all(|s| !s.starts_with("exec:")
        || matches!(
            s.as_str(),
            "exec:dumpsys battery" | "exec:dumpsys connectivity"
        )));
}

#[test]
fn unauthorized_usb_reports_permission_without_exec() {
    let fake = FakeAdb::new("PRIVATE unauthorized usb:1 transport_id:7");
    let dir = tempfile::tempdir().unwrap();
    let config = crate::watchdog::parse(br#"{"watchdog":{"devices":["PRIVATE"]}}"#).unwrap();
    let report = crate::with_test_adb(fake.addr(), || {
        crate::watchdog::check(
            &config,
            dir.path(),
            &std::sync::atomic::AtomicBool::new(false),
        )
    });
    assert_eq!(
        report["devices"][0]["issues"],
        serde_json::json!(["ADB_UNAUTHORIZED"])
    );
    assert!(!report.to_string().contains("PRIVATE"));
    assert!(!fake
        .commands_since(0)
        .iter()
        .any(|c| c.starts_with("exec:")));
}

#[test]
fn hub_only_autonomy_does_not_contact_adb() {
    let fake = FakeAdb::new("PRIVATE device usb:1 transport_id:7");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runs.sqlite3");
    let db = crate::scheduler::initialize(&path).unwrap();
    let config = crate::schedule::parse_autonomy(br#"{"watchdog":{"check_hub":true}}"#).unwrap();
    let report = crate::with_test_adb(fake.addr(), || {
        crate::scheduler::tick_at(
            &config,
            &db,
            &std::sync::atomic::AtomicBool::new(false),
            &path,
        )
    })
    .unwrap();
    assert_eq!(report["hub"], "HUB_UNAVAILABLE");
    assert_eq!(report["health"]["devices"], serde_json::json!([]));
    assert_eq!(report["jobs"], serde_json::json!([]));
    assert!(report.get("telegram").is_none());
    assert!(fake.commands().is_empty());
}

#[path = "settings_lab.rs"]
mod settings_lab;

#[test]
fn settings_worker_logs_confirmation_and_recovers_without_resending() {
    let lab = FakeAdb::new("A device usb:1 transport_id:7");
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("native-runs.sqlite3");
    let dir = temp.path().join("device-input");
    let run = |key: &str| {
        let req = serde_json::json!({"op":"start","instance":"native-usb","scenario":"settings_check","version":"1.0.0","params":{},"bindings":{"A":"7"},"cli_key":key});
        let wire = format!("{req}\nGO\n");
        let mut out = vec![];
        crate::with_test_adb(lab.addr(), || {
            crate::runner::worker(path.clone(), wire.as_bytes(), &mut out)
        })
        .unwrap();
        let db = crate::journal::Journal::open(&path).unwrap();
        let id = db.previous_request(&req).unwrap().unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        let data: String = conn
            .query_row(
                "SELECT result FROM run_targets WHERE run_id=? AND device_id='A'",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        serde_json::from_str::<Value>(&data).unwrap()
    };
    lab.set_settings(true, false);
    let unknown = run("first");
    assert_eq!(unknown["safe_retry"], false);
    assert_eq!(unknown["code"], "INPUT_OUTCOME_UNKNOWN");
    let pending = crate::input::pending(&dir, "A").unwrap().unwrap();
    assert_eq!(pending.1, "open_settings");
    lab.set_settings(true, true);
    let next = run("second");
    assert_eq!(next["status"], "succeeded");
    assert_eq!(next["step"], "settings_reconciled");
    assert_eq!(next["steps"][1]["code"], "SETTINGS_VISIBLE");
    assert!(crate::input::pending(&dir, "A").unwrap().is_none());
    assert_eq!(
        lab.commands()
            .iter()
            .filter(|s| s.starts_with("exec:am start"))
            .count(),
        1
    );
    let conn = rusqlite::Connection::open(temp.path().join("usb-input.sqlite3")).unwrap();
    let status: String = conn
        .query_row(
            "SELECT status FROM input_commands WHERE id=?",
            [pending.0],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "reconciled");
}

#[test]
fn legacy_settings_intent_is_checked_once_without_mutating_the_old_db() {
    let lab = FakeAdb::new("A device usb:1 transport_id:7");
    lab.set_settings(true, true);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("native-runs.sqlite3");
    let old = temp.path().join("script-runs.sqlite3");
    {
        let journal = crate::journal::Journal::open(&old).unwrap();
        journal.begin("legacy",&serde_json::json!({"scenario":"settings_check","version":"1.0.0","params":{},"bindings":{"A":"7"}})).unwrap();
        journal
            .progress(
                "legacy",
                "A",
                &[serde_json::json!({"id":"settings_intent","status":"succeeded"})],
            )
            .unwrap();
        journal.finish("legacy").unwrap();
    }
    let bytes = std::fs::read(&old).unwrap();
    assert!(crate::journal::unsettled_settings(temp.path(), "A").unwrap());
    assert!(!crate::journal::unsettled_settings(temp.path(), "B").unwrap());
    let request = serde_json::json!({"op":"start","instance":"native-usb","scenario":"settings_check","version":"1.0.0","params":{},"bindings":{"A":"7"}});
    crate::with_test_adb(lab.addr(), || {
        crate::runner::worker(
            path.clone(),
            format!("{request}\nGO\n").as_bytes(),
            Vec::new(),
        )
    })
    .unwrap();
    assert!(lab
        .commands()
        .iter()
        .any(|c| c == "exec:dumpsys window displays"));
    assert!(!lab.commands().iter().any(|c| c.starts_with("exec:am ")));
    assert_eq!(std::fs::read(&old).unwrap(), bytes);
    assert!(!crate::journal::unsettled_settings(temp.path(), "A").unwrap());
    let db = rusqlite::Connection::open(path).unwrap();
    let steps:String=db.query_row("SELECT group_concat(step_id,',') FROM (SELECT step_id FROM run_events ORDER BY cursor)",[],|row|row.get(0)).unwrap();
    assert_eq!(steps, "transport,settings_reconciled");
}

#[test]
fn watchdog_network_profile_roundtrip_is_local_and_never_discloses_addresses() {
    use serde_json::json;
    let fake = FakeAdb::new("PRIVATE device usb:1 transport_id:7");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("network-module.sqlite3");
    let cfg = crate::watchdog::parse(br#"{"watchdog":{"devices":["PRIVATE"]}}"#).unwrap();
    let check = || {
        let report = crate::with_test_adb(fake.addr(), || {
            crate::watchdog::check(
                &cfg,
                &dir.path().join("device-input"),
                &std::sync::atomic::AtomicBool::new(false),
            )
        });
        assert!(!report.to_string().contains("PRIVATE"));
        assert!(!report.to_string().contains("private.local"));
        assert!(!report.to_string().contains("hexasoftware"));
        report["devices"][0]["issues"].clone()
    };
    assert_eq!(check(), json!([]));
    assert!(!file.exists());
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch("CREATE TABLE phone_bindings(serial,mode,endpoint,expected_country,updated_at,cascade_id);
        INSERT INTO phone_bindings VALUES('PRIVATE','direct','','','1','');
        CREATE TABLE cascade_profiles(id,updated_at,expected_country,entry_host,entry_port,is_active);
        INSERT INTO cascade_profiles VALUES('a','1','DE','private.local',3128,1);").unwrap();
    assert_eq!(check(), json!([]));
    assert!(!fake
        .commands()
        .iter()
        .any(|c| c.contains("http_proxy") || c.contains("list packages")));
    db.execute_batch("UPDATE phone_bindings SET mode='http_proxy'")
        .unwrap();
    lock(&fake.shared.world).proxy = Some("private.local:3128\r\n".into());
    let before = std::fs::read(&file).unwrap();
    assert_eq!(check(), json!([]));
    assert_eq!(before, std::fs::read(&file).unwrap());
    lock(&fake.shared.world).proxy = Some("private.local:8888".into());
    assert_eq!(check(), json!(["PROXY_MISMATCH"]));
    db.execute_batch("UPDATE phone_bindings SET endpoint='private.local:8888'")
        .unwrap();
    assert_eq!(check(), json!([]));
    db.execute_batch("UPDATE phone_bindings SET mode='vless_cascade'")
        .unwrap();
    lock(&fake.shared.world).packages = Some("package:dev.hexasoftware.v2box.fake\n".into());
    assert_eq!(check(), json!(["V2BOX_MISSING"]));
    lock(&fake.shared.world).packages = Some("package:dev.hexasoftware.v2box\n".into());
    assert_eq!(check(), json!(["V2BOX_INACTIVE"]));
    lock(&fake.shared.world).connectivity = DEFAULT_CONNECTIVITY.replace("WIFI", "VPN");
    assert_eq!(check(), json!([]));
    assert!(fake.rejected().is_empty());
    assert!(!fake
        .commands()
        .iter()
        .any(|c| c.contains("curl") || c.contains("settings put")));
}

#[test]
fn region_worker_only_checks_country_after_explicit_opt_in() {
    use serde_json::json;
    for (params, online) in [
        (json!({"region":"DE"}), false),
        (json!({"region":"DE","check_network":false}), false),
        (json!({"region":"DE","check_network":true}), true),
    ] {
        let lab = FakeAdb::new("A device usb:1 transport_id:7");
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("native-runs.sqlite3");
        let req = json!({"op":"start","instance":"native-usb","scenario":"phone_geo_setup","version":"1.0.0","params":params,"bindings":{"A":"7"},"cli_key":"region"});
        let wire = format!("{req}\nGO\n");
        let mut out = vec![];
        crate::with_test_adb(lab.addr(), || {
            crate::runner::worker(path.clone(), wire.as_bytes(), &mut out)
        })
        .unwrap();
        let conn = rusqlite::Connection::open(path).unwrap();
        let data: String = conn
            .query_row(
                "SELECT result FROM run_targets WHERE device_id='A'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let result: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(result["last_ok_step"], "env_setup", "{result}");
        assert_eq!(
            result["status"],
            if online { "failed" } else { "succeeded" }
        );
        if online {
            assert_eq!(result["code"], "NETWORK_COUNTRY_MISMATCH");
        }
        assert!(!data.contains("203.0.113") && !data.contains("PL"));
        assert_eq!(
            lab.commands()
                .iter()
                .filter(|s| s.starts_with("exec:curl"))
                .count(),
            usize::from(online)
        );
        assert_eq!(
            lab.commands()
                .iter()
                .filter(|s| s.as_str() == "exec:dumpsys connectivity")
                .count(),
            if online { 2 } else { 0 }
        );
        assert!(lab.rejected().is_empty());
        assert!(!temp.path().join("network-module.sqlite3").exists());
    }
}

#[test]
fn proxy_plan_binds_profile_device_and_prior_setting() {
    use crate::proxy::{prepare_in, Action};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let db = rusqlite::Connection::open(dir.join("network-module.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TABLE phone_bindings(serial,mode,endpoint,expected_country,updated_at,cascade_id);
        INSERT INTO phone_bindings VALUES('A','http_proxy','office.example:8080','','1','')",
    )
    .unwrap();
    db.execute_batch(
        "CREATE TABLE phone_exit_states(serial,checked_at,exit_ip);
        INSERT INTO phone_exit_states VALUES('A','now','203.0.113.8'),('B','now','203.0.113.9');",
    )
    .unwrap();
    let stamp = |serial: &str| {
        db.query_row(
            "SELECT checked_at FROM phone_exit_states WHERE serial=?",
            [serial],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
    };
    let lab = FakeAdb::new("A device usb:1 transport_id:7");
    let writes = || {
        lab.commands()
            .iter()
            .filter(|s| s.starts_with("exec:settings put"))
            .count()
    };
    crate::with_test_adb(lab.addr(), || {
        let plan = |a| prepare_in(dir.to_owned(), "A", "7", a).unwrap();
        let initial = plan(Action::Apply);
        assert!(initial.description().contains("office.example:8080"));
        db.execute_batch("UPDATE phone_bindings SET updated_at='2'")
            .unwrap();
        assert!(initial.execute().is_err());
        assert_eq!(writes(), 0);
        let external = plan(Action::Apply);
        lock(&lab.shared.world).proxy = Some("other.example:80".into());
        assert!(external.execute().is_err());
        assert_eq!(writes(), 0);
        lock(&lab.shared.world).proxy = None;
        let lost = plan(Action::Apply);
        lab.drop_track_on_next_exec();
        assert!(lost.execute().is_err());
        assert_eq!(writes(), 0);
        let ready = plan(Action::Apply);
        assert_eq!(writes(), 0);
        assert_eq!(stamp("A"), "now");
        ready.execute().unwrap();
        assert_eq!(stamp("A"), "");
        assert_eq!(stamp("B"), "now");
        assert_eq!(writes(), 1);
        assert_eq!(
            lock(&lab.shared.world).proxy.as_deref(),
            Some("office.example:8080")
        );
        plan(Action::Read).execute().unwrap();
        plan(Action::Apply).execute().unwrap();
        assert_eq!(writes(), 1);
        plan(Action::Restore).execute().unwrap();
        assert_eq!(writes(), 2);
        assert_eq!(lock(&lab.shared.world).proxy.as_deref(), Some(":0"));
        assert!(prepare_in(dir.to_owned(), "A", "7", Action::Restore).is_err());
        assert!(lab.rejected().is_empty());
    });
}

#[test]
fn wifi_status_is_read_only_on_the_original_transport() {
    let lab = FakeAdb::new("A device usb:1 transport_id:7");
    crate::with_test_adb(lab.addr(), || {
        let session = crate::usb::Session::open().unwrap();
        let device = crate::usb::Device::new("A", "7");
        let read =
            || device.read_in_session("wifi_status", &serde_json::Value::Null, Some(&session));
        assert_eq!(read().unwrap(), b"Wifi is connected to \"Lab\"\n");
        lab.set_devices("A device usb:1 transport_id:9");
        assert!(read().is_err());
    });
    assert_eq!(
        lab.commands()
            .iter()
            .filter(|s| s.as_str() == "exec:cmd wifi status")
            .count(),
        1
    );
}

#[test]
fn dns_confirmation_checks_mode_provider_and_transport_before_writing() {
    use crate::proxy::DnsPlan;
    let dir = tempfile::tempdir().unwrap();
    let lab = FakeAdb::new("A device usb:1 transport_id:7");
    let set = |value: &str| lock(&lab.shared.world).dns = Some(value.into());
    let plan = || DnsPlan::prepare_in(dir.path().into(), "A", "7");
    crate::with_test_adb(lab.addr(), || {
        for raw in [
            "off\nnull\n",
            "opportunistic\nnull\n",
            "hostname\nnull\n",
            "hostname\nname\nextra\n",
            "error",
        ] {
            set(raw);
            assert!(plan().is_err());
        }
        set("hostname\nfirst.example\n");
        let p = plan().unwrap();
        set("hostname\nsecond.example\n");
        assert!(p.execute().is_err());
        let p = plan().unwrap();
        lab.set_devices("A device usb:1 transport_id:9");
        assert!(p.execute().is_err());
    });
    assert!(lab
        .commands()
        .iter()
        .all(|s| !s.starts_with("exec:settings put")));
    assert!(!lab.commands().join(" ").contains("second.example"));
}

#[test]
fn dns_disable_confirms_readback_and_invalidates_only_this_exit() {
    use crate::proxy::DnsPlan;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let db = rusqlite::Connection::open(dir.join("network-module.sqlite3")).unwrap();
    db.execute_batch("CREATE TABLE phone_exit_states(serial,checked_at);INSERT INTO phone_exit_states VALUES('A','now'),('B','now');").unwrap();
    let lab = FakeAdb::new("A device usb:1 transport_id:7");
    lock(&lab.shared.world).dns = Some("hostname\noriginal.example\n".into());
    crate::with_test_adb(lab.addr(), || {
        let p = DnsPlan::prepare_in(dir.into(), "A", "7").unwrap();
        assert!(!lab
            .commands()
            .iter()
            .any(|s| s.starts_with("exec:settings put")));
        p.execute().unwrap();
        assert!(crate::input::pending(&dir.join("device-input"), "A")
            .unwrap()
            .is_none());
        assert_eq!(
            lock(&lab.shared.world).dns.as_deref(),
            Some("off\noriginal.example\n")
        );
        assert!(DnsPlan::prepare_in(dir.into(), "A", "7").is_err());
        assert!(DnsPlan::reconcile_in(dir, "A", "7")
            .unwrap()
            .contains("отключён"));
    });
    assert_eq!(
        db.query_row(
            "SELECT serial FROM phone_exit_states WHERE checked_at='now'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "B"
    );
    assert_eq!(
        db.query_row(
            "SELECT checked_at FROM phone_exit_states WHERE serial='A'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        ""
    );
    assert_eq!(
        lab.commands()
            .iter()
            .filter(|s| s.starts_with("exec:settings put"))
            .count(),
        1
    );
}

#[test]
fn dns_unconfirmed_write_never_replays_or_resolves_another_action() {
    use crate::proxy::DnsPlan;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let input = dir.join("device-input");
    let lab = FakeAdb::new("A device usb:1 transport_id:7");
    lock(&lab.shared.world).dns = Some("hostname\nblocked.example\n".into());
    crate::with_test_adb(lab.addr(), || {
        for _ in 0..2 {
            assert!(DnsPlan::prepare_in(dir.into(), "A", "7")
                .unwrap()
                .execute()
                .is_err());
            assert!(DnsPlan::reconcile_in(dir, "A", "7").is_err());
            assert_eq!(
                crate::input::pending(&input, "A").unwrap().unwrap().1,
                "private_dns_off"
            );
        }
        lab.set_devices("A device usb:1 transport_id:9");
        lock(&lab.shared.world).dns = Some("off\nblocked.example\n".into());
        DnsPlan::reconcile_in(dir, "A", "9").unwrap();
        let other = crate::input::claim(&input, "A")
            .unwrap()
            .begin("tap")
            .unwrap();
        assert!(DnsPlan::reconcile_in(dir, "A", "9").is_err());
        assert_eq!(
            crate::input::pending(&input, "A").unwrap().unwrap().0,
            other
        );
    });
    assert_eq!(
        lab.commands()
            .iter()
            .filter(|s| s.starts_with("exec:settings put"))
            .count(),
        1
    );
}

#[test]
fn v2box_uses_one_usb_session_and_only_taps_if_disconnected() {
    for connected in [true, false] {
        let fake = FakeAdb::new("A device usb:1 model:Pixel transport_id:7");
        lock(&fake.shared.world).v2box = Some(connected);
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("device-input");
        crate::with_test_adb(fake.addr(), || {
            let session = crate::usb::Session::open().unwrap();
            crate::usb::Device::new("A", "7")
                .apply_vless(
                    zeroize::Zeroizing::new("vless://test@host:443".into()),
                    &dir,
                    &session,
                    || true,
                )
                .unwrap();
        });
        assert!(fake.rejected().is_empty());
        assert_eq!(
            fake.commands()
                .iter()
                .filter(|s| s.starts_with("exec:input tap"))
                .count(),
            usize::from(!connected)
        );
        assert_eq!(crate::input::pending(&dir, "A").unwrap(), None);
    }
}
