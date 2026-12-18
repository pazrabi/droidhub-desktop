//! Optional scrcpy 5.0.1 transport, scoped to one verified USB session.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    net::Shutdown,
    path::Path,
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

const ERROR: &str = "VIDEO_FAILED";
const UNKNOWN: &str = "INPUT_OUTCOME_UNKNOWN";
pub const MAX_PASTE: usize = (1 << 18) - 14;
const MAX_COPY: usize = (1 << 18) - 5;
const SERVER: &str = "764eb6f79811d5211fe9df341120882ba9994c7a61b897d7bf3fb662e53bc536";

const SERVER_LIMIT: u64 = 1 << 20;

// Validate the same bytes we upload. A probe made earlier in Settings is not sufficient.
fn server_bytes(path: &Path) -> Option<Vec<u8>> {
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > SERVER_LIMIT {
        return None;
    }
    let mut data = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(SERVER_LIMIT + 1)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() as u64 == meta.len() && format!("{:x}", Sha256::digest(&data)) == SERVER)
        .then_some(data)
}

pub fn verified_server(path: &Path) -> bool {
    server_bytes(path).is_some()
}

#[test]
fn rejects_missing_empty_wrong_and_oversize_servers_without_adb() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("scrcpy-server");
    assert!(!verified_server(dir.path()));
    assert!(!verified_server(&file));
    let out = std::fs::File::create(&file).unwrap();
    assert!(!verified_server(&file));
    out.set_len(SERVER_LIMIT + 1).unwrap();
    drop(out);
    assert!(!verified_server(&file));
    std::fs::write(&file, b"5.0.1").unwrap();
    assert!(!verified_server(&file));
}

pub const MAX_TYPED: usize = 300;

pub enum Input {
    Typed(Zeroizing<String>),
    Edit {
        code: u8,
        shift: bool,
    },
    Paste(String),
    Copy {
        cut: bool,
    },
    SelectAll,
    Scroll {
        point: (u32, u32),
        size: (u32, u32),
        delta: (f32, f32),
    },
}
impl Input {
    fn packet(self) -> Probe<(&'static str, Zeroizing<Vec<u8>>)> {
        let mut b = Zeroizing::new(Vec::new());
        let kind = match self {
            Self::Paste(text) => {
                let t = Zeroizing::new(text);
                if t.is_empty() || t.len() > MAX_PASTE {
                    return Err("INVALID_TEXT");
                }
                b.push(9);
                b.extend(0u64.to_be_bytes());
                b.push(1);
                b.extend((t.len() as u32).to_be_bytes());
                b.extend(t.as_bytes());
                "paste"
            }
            Self::Copy { cut } => {
                b.extend([8, if cut { 2 } else { 1 }]);
                if cut {
                    "cut"
                } else {
                    "copy"
                }
            }
            Self::Typed(text) => {
                if text.is_empty() || text.len() > MAX_TYPED || text.chars().any(char::is_control) {
                    return Err("INVALID_TEXT");
                }
                b.push(1);
                b.extend((text.len() as u32).to_be_bytes());
                b.extend(text.as_bytes());
                "text"
            }
            Self::SelectAll | Self::Edit { .. } => {
                let (code, meta, kind) = match self {
                    Self::SelectAll => (29u32, 0x1000u32, "select_all"),
                    Self::Edit { code, shift }
                        if matches!(code, 19..=22 | 61 | 66 | 67 | 92 | 93 | 112 | 122 | 123) =>
                    {
                        (u32::from(code), u32::from(shift), "key")
                    }
                    _ => return Err("INVALID_KEY"),
                };
                for action in [0, 1] {
                    b.extend([0, action]);
                    b.extend(code.to_be_bytes());
                    b.extend(0u32.to_be_bytes());
                    b.extend(meta.to_be_bytes());
                }
                kind
            }
            Self::Scroll {
                point: (x, y),
                size: (w, h),
                delta: (dx, dy),
            } => {
                if x >= w || y >= h || w > 65535 || h > 65535 || !dx.is_finite() || !dy.is_finite()
                {
                    return Err("INVALID_POSITION");
                }
                b.push(3);
                b.extend(x.to_be_bytes());
                b.extend(y.to_be_bytes());
                b.extend((w as u16).to_be_bytes());
                b.extend((h as u16).to_be_bytes());
                for d in [dx, dy] {
                    b.extend(((d.clamp(-1., 1.) * 32767.) as i16).to_be_bytes());
                }
                b.extend(0u32.to_be_bytes());
                "scroll"
            }
        };
        Ok((kind, b))
    }
}

fn reply(r: &mut impl Read) -> Probe<Option<Zeroizing<String>>> {
    let mut header = [0; 5];
    r.read_exact(&mut header).map_err(|_| UNKNOWN)?;
    let n = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
    if header[0] != 0 || n > MAX_COPY {
        return Err(UNKNOWN);
    }
    if n == 0 {
        return Ok(None);
    }
    let mut buf = Zeroizing::new(vec![0; n]);
    r.read_exact(&mut buf).map_err(|_| UNKNOWN)?;
    Ok(Some(Zeroizing::new(
        String::from_utf8_lossy(&buf).into_owned(),
    )))
}

pub struct Control {
    socket: Mutex<TcpStream>,
    serial: String,
    session: Arc<Session>,
    process: TcpStream,
    closed: std::sync::atomic::AtomicBool,
}
impl Control {
    pub fn close(&self) {
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        let _ = self.process.shutdown(Shutdown::Both);
        if let Ok(s) = self.socket.try_lock() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
    pub fn send(
        &self,
        input: Input,
        storage: &Path,
        guard: &Arc<Session>,
    ) -> Probe<Option<Zeroizing<String>>> {
        if !Arc::ptr_eq(&self.session, guard) {
            return Err(CHANGED);
        }
        let read_reply = matches!(input, Input::Copy { .. });
        let (kind, bytes) = input.packet()?;
        let mut socket = self
            .socket
            .try_lock()
            .map_err(|_| "INPUT_BUSY_OR_PENDING")?;
        let lease =
            crate::input::claim(storage, &self.serial).map_err(|_| "INPUT_BUSY_OR_PENDING")?;
        self.session.check()?;
        if self.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(CHANGED);
        }
        let id = lease.begin(kind).map_err(|_| "INPUT_JOURNAL_FAILED")?;
        if self.session.check().is_err() || self.closed.load(std::sync::atomic::Ordering::Acquire) {
            lease.finish(&id, "not_sent").map_err(|_| UNKNOWN)?;
            return Err(CHANGED);
        }
        let result = socket.write_all(&bytes).map_err(|_| UNKNOWN).and_then(|_| {
            if read_reply {
                reply(&mut *socket)
            } else {
                Ok(None)
            }
        });
        // A delayed reply must never satisfy a later request.
        if result.is_err()
            || self.session.check().is_err()
            || self.closed.load(std::sync::atomic::Ordering::Acquire)
        {
            self.close();
            return Err(UNKNOWN);
        }
        lease.finish(&id, "confirmed").map_err(|_| UNKNOWN)?;
        result
    }
}
impl Drop for Control {
    fn drop(&mut self) {
        self.close()
    }
}

fn push(s: &mut (impl Read + Write), remote: &str, data: &[u8]) -> Probe<()> {
    fn part(s: &mut impl Write, tag: &[u8], data: &[u8]) -> Probe<()> {
        s.write_all(tag)
            .and_then(|_| s.write_all(&(data.len() as u32).to_le_bytes()))
            .and_then(|_| s.write_all(data))
            .map_err(code)
    }
    part(s, b"SEND", format!("{remote},33152").as_bytes())?;
    for chunk in data.chunks(65536) {
        part(s, b"DATA", chunk)?
    }
    part(s, b"DONE", &[])?;
    let mut ack = [0; 8];
    s.read_exact(&mut ack).map_err(code)?;
    if &ack[..4] != b"OKAY" {
        return Err(ERROR);
    }
    Ok(())
}
impl Device<'_> {
    fn inspector_socket(&self, session: &Session, service: &str) -> Probe<TcpStream> {
        session.check()?;
        let mut s = connect(self.addr)?;
        select(&mut s, &format!("host:transport-id:{}", self.transport))?;
        session.check()?;
        select(&mut s, service)?;
        Ok(s)
    }
    pub fn inspector(
        &self,
        session: Arc<Session>,
        path: &Path,
        cancel: impl Fn() -> bool,
    ) -> Probe<(TcpStream, Arc<Control>)> {
        let data = server_bytes(path).ok_or("INSPECTOR_SERVER_INVALID")?;
        self.open_inspector(session, &data, cancel)
    }
    fn open_inspector(
        &self,
        session: Arc<Session>,
        data: &[u8],
        cancel: impl Fn() -> bool,
    ) -> Probe<(TcpStream, Arc<Control>)> {
        self.check()?;
        if cancel() {
            return Err(ERROR);
        }
        let id = getrandom::u64().map_err(|_| ERROR)?;
        let scid = (id as u32 & 0x7fffffff).max(1);
        let remote = format!("/data/local/tmp/scrcpy_{id:016x}.jar");
        let service = format!("localabstract:scrcpy_{scid:08x}");
        let open = || {
            push(
                &mut self.inspector_socket(&session, "sync:")?,
                &remote,
                data,
            )?;
            if cancel() {
                return Err(ERROR);
            }
            let process=self.inspector_socket(&session,&format!("shell:CLASSPATH={remote} app_process / com.genymobile.scrcpy.Server 5.0.1 scid={scid:08x} tunnel_forward=true audio=false control=true clipboard_autosync=false cleanup=true power_on=false max_fps=60 video_bit_rate=6000000 send_device_meta=false send_frame_meta=false send_dummy_byte=true send_stream_meta=false"))?;
            let until = Instant::now() + Duration::from_secs(8);
            let video = loop {
                session.check()?;
                if cancel() || Instant::now() >= until {
                    return Err(ERROR);
                }
                if let Ok(mut socket) = self.inspector_socket(&session, &service) {
                    let mut dummy = [1];
                    if socket.read_exact(&mut dummy).is_ok() && dummy == [0] {
                        break socket;
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            video.set_read_timeout(None).map_err(code)?;
            let socket = self.inspector_socket(&session, &service)?;
            session.check()?;
            Ok((
                video,
                Arc::new(Control {
                    socket: Mutex::new(socket),
                    serial: self.serial.into(),
                    session: session.clone(),
                    process,
                    closed: false.into(),
                }),
            ))
        };
        let result = open();
        if result.is_err() && session.check().is_ok() {
            let _ = self.inspector_socket(&session, &format!("shell:rm -f {remote}"));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn clipboard_commands_have_python_limits_and_utf8_byte_lengths() {
        let t = "Привет 👋";
        let b = Input::Paste(t.into()).packet().unwrap().1;
        assert_eq!(&b[..10], &[9, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(&b[10..14], &(t.len() as u32).to_be_bytes());
        assert_eq!(&b[14..], t.as_bytes());
        assert!(Input::Paste("x".repeat(MAX_PASTE)).packet().is_ok());
        assert!(Input::Paste("x".repeat(MAX_PASTE + 1)).packet().is_err());
        assert!(Input::Paste(String::new()).packet().is_err());
        assert_eq!(&*Input::Copy { cut: true }.packet().unwrap().1, &[8, 2]);
        let keys = Input::SelectAll.packet().unwrap().1;
        assert_eq!(keys.len(), 28);
        assert_eq!(&keys[10..16], &[0, 0, 16, 0, 0, 1]);
    }

    #[test]
    fn bad_clipboard_replies_never_return_partial_text() {
        for bytes in [
            &[0, 0, 0, 0, 2, 1][..],
            &[1, 0, 0, 0, 0],
            &[0, 0, 4, 0, 0],
            &[0, 255, 255, 255, 255],
        ] {
            assert!(reply(&mut &bytes[..]).is_err());
        }
        assert!(reply(&mut &[0, 0, 0, 0, 0][..]).unwrap().is_none());
    }

    #[test]
    fn wheel_packet_matches_desktop_fixed_point_and_clamps_both_axes() {
        let packet = |x, delta| {
            Input::Scroll {
                point: (x, 200),
                size: (500, 1000),
                delta,
            }
            .packet()
        };
        assert_eq!(
            &*packet(100, (0.25, 0.25)).unwrap().1,
            &[3, 0, 0, 0, 100, 0, 0, 0, 200, 1, 244, 3, 232, 31, 255, 31, 255, 0, 0, 0, 0]
        );
        assert_eq!(
            &packet(100, (-4., 9.)).unwrap().1[13..17],
            &[128, 1, 127, 255]
        );
        assert!(packet(500, (1., 1.)).is_err());
        assert!(packet(0, (f32::NAN, 0.)).is_err());
    }

    fn request(s: &mut TcpStream) -> String {
        let mut header = [0; 4];
        s.read_exact(&mut header).unwrap();
        let mut b =
            vec![0; usize::from_str_radix(std::str::from_utf8(&header).unwrap(), 16).unwrap()];
        s.read_exact(&mut b).unwrap();
        s.write_all(b"OKAY").unwrap();
        String::from_utf8(b).unwrap()
    }
    fn session() -> (Arc<Session>, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let s = connect(l.local_addr().unwrap()).unwrap();
        s.set_nonblocking(true).unwrap();
        (Arc::new(Session(s)), l.accept().unwrap().0)
    }

    #[test]
    fn mock_usb_handshake_routes_only_explicit_clipboard_actions() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let device = Device {
            addr: listener.local_addr().unwrap(),
            serial: "TEST1",
            transport: "1",
        };
        let (guard, _peer) = session();
        let fixture = std::thread::spawn(move || {
            let accept = || {
                let s = listener.accept().unwrap().0;
                s.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
                s
            };
            for (cmd, answer) in [
                (
                    "host:devices-l",
                    "TEST1 device usb:1-1 model:Mock transport_id:1\n",
                ),
                ("host-transport-id:1:get-serialno", "TEST1"),
            ] {
                let mut s = accept();
                assert_eq!(request(&mut s), cmd);
                write!(s, "{:04x}{answer}", answer.len()).unwrap();
            }
            let next = || {
                let mut s = accept();
                assert_eq!(request(&mut s), "host:transport-id:1");
                let cmd = request(&mut s);
                (s, cmd)
            };
            let (mut sync, cmd) = next();
            assert_eq!(cmd, "sync:");
            for tag in [b"SEND", b"DATA", b"DONE"] {
                let mut header = [0; 8];
                sync.read_exact(&mut header).unwrap();
                assert_eq!(&header[..4], tag);
                let mut b = vec![0; u32::from_le_bytes(header[4..].try_into().unwrap()) as usize];
                sync.read_exact(&mut b).unwrap();
                if tag == b"DATA" {
                    assert_eq!(b, b"fixture")
                }
            }
            sync.write_all(b"OKAY\0\0\0\0").unwrap();
            let (_process, cmd) = next();
            assert!(cmd.contains("clipboard_autosync=false") && cmd.contains("5.0.1 scid="));
            let (mut video, service) = next();
            assert!(service.starts_with("localabstract:scrcpy_"));
            video.write_all(&[0, 42]).unwrap();
            let (mut ctrl, second) = next();
            assert_eq!(service, second);
            let mut typed = [0; 7];
            ctrl.read_exact(&mut typed).unwrap();
            assert_eq!(typed, [1, 0, 0, 0, 2, 0xd0, 0xaf]);
            let mut keys = [0; 28];
            ctrl.read_exact(&mut keys).unwrap();
            assert_eq!(&keys[..14], &[0, 0, 0, 0, 0, 22, 0, 0, 0, 0, 0, 0, 0, 1]);
            assert_eq!(&keys[14..], &[0, 1, 0, 0, 0, 22, 0, 0, 0, 0, 0, 0, 0, 1]);
            let mut b = [0; 2];
            ctrl.read_exact(&mut b).unwrap();
            assert_eq!(b, [8, 1]);
            ctrl.write_all(&[0, 0, 0, 0, 4]).unwrap();
            ctrl.write_all("🙂".as_bytes()).unwrap();
            ctrl.read_exact(&mut b).unwrap();
            assert_eq!(b, [8, 2]);
            ctrl.write_all(&[1, 0, 0, 0, 0]).unwrap();
        });
        let (mut stream, c) = device
            .open_inspector(guard.clone(), b"fixture", || false)
            .unwrap();
        let mut frame = [0];
        stream.read_exact(&mut frame).unwrap();
        assert_eq!(frame, [42]);
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("input");
        let (other, _keep) = session();
        assert_eq!(c.send(Input::SelectAll, &dir, &other).unwrap_err(), CHANGED);
        assert!(c
            .send(Input::Typed(Zeroizing::new("Я".into())), &dir, &guard)
            .unwrap()
            .is_none());
        assert!(c
            .send(
                Input::Edit {
                    code: 22,
                    shift: true
                },
                &dir,
                &guard
            )
            .unwrap()
            .is_none());
        assert!(crate::input::pending(&dir, "TEST1").unwrap().is_none());
        let text = c
            .send(Input::Copy { cut: false }, &dir, &guard)
            .unwrap()
            .unwrap();
        assert_eq!(text.as_str(), "🙂");
        assert_eq!(
            c.send(Input::Copy { cut: true }, &dir, &guard).unwrap_err(),
            UNKNOWN
        );
        assert!(c.send(Input::SelectAll, &dir, &guard).is_err());
        assert!(crate::input::pending(&dir, "TEST1").unwrap().is_some());
        fixture.join().unwrap();
    }
}

#[test]
fn edit_keys_and_text_match_the_desktop_wire_format() {
    let (kind, bytes) = Input::Edit {
        code: 21,
        shift: true,
    }
    .packet()
    .unwrap();
    assert_eq!(kind, "key");
    assert_eq!(&bytes[..14], &[0, 0, 0, 0, 0, 21, 0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(&bytes[14..], &[0, 1, 0, 0, 0, 21, 0, 0, 0, 0, 0, 0, 0, 1]);
    assert!(Input::Edit {
        code: 26,
        shift: false
    }
    .packet()
    .is_err());
    let (kind, bytes) = Input::Typed(Zeroizing::new("Я🙂".into())).packet().unwrap();
    assert_eq!(kind, "text");
    assert_eq!(&bytes[..5], &[1, 0, 0, 0, 6]);
    assert_eq!(&bytes[5..], "Я🙂".as_bytes());
    for text in [String::new(), "x\ny".into(), "я".repeat(MAX_TYPED / 2 + 1)] {
        assert!(Input::Typed(Zeroizing::new(text)).packet().is_err());
    }
}
