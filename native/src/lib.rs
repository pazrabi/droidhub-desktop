#[cfg(feature = "eframe")]
mod alerts;
#[cfg(feature = "eframe")]
pub mod hub_client;
#[cfg(any(target_os = "macos", all(test, unix)))]
mod mac_install;
#[cfg(feature = "eframe")]
pub mod maintenance;
#[cfg(feature = "eframe")]
pub mod network_profile;
#[cfg(feature = "eframe")]
pub mod proxy;
#[cfg(feature = "eframe")]
pub mod schedule_service;
#[cfg(feature = "eframe")]
mod settings_check;
#[cfg(feature = "eframe")]
pub mod telegram;
pub mod verify_package;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::TcpStream,
    time::Duration,
};

const DEMO: &str = "A001 device usb:1-1 model:Pixel_8 transport_id:1
A002 offline usb:1-2 model:Galaxy_S23 transport_id:2
A003 unauthorized usb:1-3 transport_id:3
A004 device usb:1-4 model:Pixel_7 transport_id:4
A004 device usb:1-5 model:Pixel_7 transport_id:5";

fn inventory(input: &str) -> io::Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut serials = HashMap::new();
    let mut ids = HashMap::new();
    for line in input.lines().filter(|l| !l.trim().is_empty()) {
        let mut fields = line.split_whitespace();
        let serial = fields.next().unwrap();
        let state = fields.next().ok_or(io::ErrorKind::InvalidData)?;
        let mut attrs = HashMap::new();
        for (key, value) in fields.filter_map(|v| v.split_once(':')) {
            if attrs.insert(key, value).is_some() {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        let usb = attrs.get("usb").copied().filter(|s| !s.is_empty());
        let transport = attrs
            .get("transport_id")
            .copied()
            .filter(|s| s.parse::<u64>().is_ok_and(|n| n > 0 && n.to_string() == *s));
        *serials.entry(serial).or_insert(0) += 1;
        if let Some(id) = transport {
            *ids.entry(id).or_insert(0) += 1;
        }
        let model = attrs
            .get("model")
            .unwrap_or(&"Неизвестная модель")
            .replace('_', " ");
        rows.push((serial, state, usb, transport, model));
    }
    let mut result = Vec::with_capacity(rows.len());
    for (serial, state, usb, transport, model) in rows {
        let status = if serials[serial] > 1 || transport.is_some_and(|id| ids[id] > 1) {
            "conflict"
        } else if serial.contains(':') || serial.starts_with("emulator-") {
            "unsupported"
        } else {
            match state {
                "device" if usb.is_some() && transport.is_some() => "ready",
                "offline" | "unauthorized" => state,
                _ => "unsupported",
            }
        };
        result.push(json!({
            "serial": serial, "state": state, "model": model,
            "usb": usb, "transport": transport, "status": status
        }));
    }
    Ok(result)
}

fn query(stream: impl Read + Write) -> io::Result<String> {
    request(stream, "host:devices-l")
}

fn request(mut stream: impl Read + Write, service: &str) -> io::Result<String> {
    stream.write_all(format!("{:04x}{service}", service.len()).as_bytes())?;
    let mut header = [0; 8];
    stream.read_exact(&mut header)?;
    if &header[..4] != b"OKAY" || !header[4..].iter().all(u8::is_ascii_hexdigit) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let size = usize::from_str_radix(std::str::from_utf8(&header[4..]).unwrap(), 16).unwrap();
    let mut data = vec![0; size];
    stream.read_exact(&mut data)?;
    String::from_utf8(data).map_err(|_| io::ErrorKind::InvalidData.into())
}

pub mod monitor;
pub mod usb;

pub fn scan(demo: bool) -> io::Result<Vec<Value>> {
    if demo {
        return inventory(DEMO);
    }
    scan_at(adb_addr())
}
fn scan_at(addr: std::net::SocketAddr) -> io::Result<Vec<Value>> {
    let timeout = Duration::from_secs(3);
    let socket = TcpStream::connect_timeout(&addr, timeout)?;
    socket.set_read_timeout(Some(timeout))?;
    socket.set_write_timeout(Some(timeout))?;
    let rows = inventory(&query(socket)?)?;
    #[cfg(windows)]
    {
        let mut rows = rows;
        if !rows.is_empty() {
            let elapsed = Duration::from_secs(1);
            let types = (|| -> io::Result<String> {
                let s = TcpStream::connect_timeout(&addr, elapsed)?;
                s.set_read_timeout(Some(elapsed))?;
                s.set_write_timeout(Some(elapsed))?;
                request(s, "host:track-devices-proto-text")
            })();
            if let Ok(data) = types {
                enrich(&mut rows, &data);
            }
        }
        Ok(rows)
    }
    #[cfg(not(windows))]
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn demo() {
        let rows = inventory(DEMO).unwrap();
        assert_eq!(
            rows.iter()
                .map(|v| v["status"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["ready", "offline", "unauthorized", "conflict", "conflict"]
        );
    }
    #[test]
    fn ambiguous() {
        let rows =
            inventory("a device usb:1 transport_id:8\nb device usb:2 transport_id:8").unwrap();
        assert!(rows.iter().all(|v| v["status"] == "conflict"));
    }
    #[test]
    fn reject_unconfirmed() {
        for row in [
            "a device transport_id:7",
            "a device usb:1 transport_id:0",
            "host:5555 device usb:1 transport_id:7",
            "emulator-5554 device usb:1 transport_id:7",
        ] {
            assert_eq!(inventory(row).unwrap()[0]["status"], "unsupported");
        }
    }
    #[test]
    fn protocol() {
        for (reply, ok) in [
            ("OKAY0000", true),
            ("OKAY0003abc", true),
            ("FAIL0000", false),
            ("OKAY0003ab", false),
            ("OKAYzzzz", false),
        ] {
            let mut wire = io::Cursor::new([vec![0; 18], reply.as_bytes().to_vec()].concat());
            let result = query(&mut wire);
            assert_eq!(result.is_ok(), ok);
            assert_eq!(&wire.get_ref()[..18], b"000ehost:devices-l");
        }
    }
}

#[test]
fn fragmented_adb_inventory() {
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let server = std::thread::spawn(move || {
        let (mut peer, _) = listener.accept().unwrap();
        let mut request = [0; 18];
        peer.read_exact(&mut request).unwrap();
        assert_eq!(&request, b"000ehost:devices-l");
        let body = "demo device usb:1 model:Test_Model transport_id:5";
        for chunk in format!("OKAY{:04x}{body}", body.len()).as_bytes().chunks(3) {
            peer.write_all(chunk).unwrap();
        }
    });
    let rows = inventory(&query(socket).unwrap()).unwrap();
    server.join().unwrap();
    assert_eq!(rows[0]["model"], "Test Model");
    assert_eq!(rows[0]["status"], "ready");
}

#[cfg(any(windows, test))]
fn enrich(rows: &mut [Value], text: &str) {
    let mut connections = HashMap::new();
    let mut fields: HashMap<&str, &str> = HashMap::new();
    let mut active = false;
    for line in text.lines() {
        match line {
            "device {" => {
                active = true;
                fields.clear();
            }
            "}" if active => {
                active = false;
                if let (Some(serial), Some(tid), Some(kind)) = (
                    fields.get("serial"),
                    fields.get("transport_id"),
                    fields.get("connection_type"),
                ) {
                    if let Ok(name) = serde_json::from_str::<String>(serial) {
                        connections
                            .entry((name, *tid))
                            .and_modify(|v| *v = "ambiguous")
                            .or_insert(*kind);
                    }
                }
            }
            _ if active => {
                if let Some((k, v)) = line.strip_prefix("  ").and_then(|l| l.split_once(": ")) {
                    if fields.insert(k, v).is_some() {
                        active = false;
                    }
                }
            }
            _ => {}
        }
    }
    for row in rows {
        if row["status"] == "conflict" {
            continue;
        }
        let (Some(name), Some(id)) = (row["serial"].as_str(), row["transport"].as_str()) else {
            continue;
        };
        match connections.get(&(name.to_string(), id)).copied() {
            Some("USB")
                if !name.contains(':')
                    && !name.starts_with("emulator-")
                    && row["usb"].is_null() =>
            {
                row["usb"] = json!(format!("transport:{id}"));
                if row["state"] == "device" {
                    row["status"] = json!("ready");
                }
            }
            Some("SOCKET" | "ambiguous") => {
                row["usb"] = Value::Null;
                row["status"] = json!("unsupported");
            }
            _ => {}
        }
    }
}
#[test]
fn windows_requires_matching_transport() {
    let mut rows = inventory(
        "a device transport_id:5\nb device usb:1 transport_id:6\nc device transport_id:7",
    )
    .unwrap();
    enrich(
        &mut rows,
        r#"device {
  serial: "a"
  transport_id: 5
  connection_type: USB
}
device {
  serial: "b"
  transport_id: 6
  connection_type: SOCKET
}
device {
  serial: "c"
  transport_id: 8
  connection_type: USB
}"#,
    );
    assert_eq!(rows[0]["status"], "ready");
    assert_eq!(rows[1]["status"], "unsupported");
    assert_eq!(rows[2]["status"], "unsupported");
}
pub mod diagnostics;
#[cfg(feature = "eframe")]
pub mod input;
#[cfg(feature = "eframe")]
pub mod journal;
pub mod phone;
#[cfg(feature = "eframe")]
pub mod region;
pub mod vault;

#[cfg(feature = "eframe")]
pub mod backup;
#[cfg(feature = "eframe")]
pub mod compare;
pub mod hotplug;
#[cfg(feature = "eframe")]
pub mod legacy_import;
#[cfg(feature = "eframe")]
pub mod storage;

#[cfg(feature = "eframe")]
pub mod pilot;

#[cfg(feature = "eframe")]
mod process_watch;

#[cfg(feature = "eframe")]
pub mod recorder;

#[cfg(feature = "eframe")]
pub mod pilot_usb;

#[cfg(feature = "eframe")]
pub mod watchdog;

fn adb_addr() -> std::net::SocketAddr {
    #[cfg(test)]
    if let Some(addr) = LAB_ADDR.get() {
        return addr;
    }
    ([127, 0, 0, 1], 5037).into()
}
#[cfg(test)]
thread_local! {
    static LAB_ADDR:std::cell::Cell<Option<std::net::SocketAddr>>=const{std::cell::Cell::new(None)};
}
#[cfg(test)]
fn with_test_adb<T>(addr: std::net::SocketAddr, f: impl FnOnce() -> T) -> T {
    assert!(addr.ip().is_loopback() && addr.port() != 5037);
    struct Reset(Option<std::net::SocketAddr>);
    impl Drop for Reset {
        fn drop(&mut self) {
            LAB_ADDR.set(self.0);
        }
    }
    let _reset = Reset(LAB_ADDR.replace(Some(addr)));
    f()
}
#[test]
fn test_endpoint_is_scoped_even_on_unwind() {
    let normal = adb_addr();
    let local = ([127, 0, 0, 1], 10240).into();
    let _ = std::panic::catch_unwind(|| {
        with_test_adb(local, || {
            assert_eq!(adb_addr(), local);
            assert_eq!(std::thread::spawn(adb_addr).join().unwrap(), normal);
            panic!("end");
        })
    });
    assert_eq!(adb_addr(), normal);
}

#[cfg(feature = "eframe")]
pub mod reports;

#[cfg(all(test, feature = "eframe", not(windows)))]
mod usb_lab;

#[cfg(feature = "eframe")]
pub mod paths;
#[cfg(feature = "eframe")]
pub mod runner;

#[cfg(feature = "eframe")]
pub mod commands;
#[cfg(feature = "eframe")]
pub mod run_args;

#[cfg(feature = "eframe")]
pub mod account_warmup;
#[cfg(feature = "eframe")]
pub mod google_warmup;
#[cfg(feature = "eframe")]
pub mod google_warmup_store;
#[cfg(feature = "eframe")]
pub mod instagram_warmup;
#[cfg(feature = "eframe")]
pub mod schedule;
#[cfg(feature = "eframe")]
pub mod scheduler;
#[cfg(feature = "eframe")]
pub mod script_tools;
#[cfg(feature = "eframe")]
pub mod warmup_helpers;
