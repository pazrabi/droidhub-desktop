use droidhub_core::usb::{Device, Session};
use eframe::egui;
use std::{
    io::{self, BufReader, Read},
    net::Shutdown,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}
impl Pixels {
    pub fn png(&self) -> io::Result<Vec<u8>> {
        use image::ImageEncoder;
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                &self.rgb,
                self.width,
                self.height,
                image::ExtendedColorType::Rgb8,
            )
            .map_err(io::Error::other)?;
        Ok(bytes)
    }
}
fn frame(input: &mut impl Read) -> io::Result<Pixels> {
    let mut field = || -> io::Result<String> {
        let mut token = String::new();
        loop {
            let mut b = [0];
            input.read_exact(&mut b)?;
            if b[0].is_ascii_whitespace() && !token.is_empty() {
                return Ok(token);
            }
            if !b[0].is_ascii_alphanumeric() || token.len() >= 10 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            token.push(b[0] as char);
        }
    };
    if field()? != "P6" {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let width = field()?.parse::<u32>().map_err(io::Error::other)?;
    let height = field()?.parse::<u32>().map_err(io::Error::other)?;
    if field()? != "255"
        || width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || width * height > 12_000_000
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut rgb = vec![0; (width * height * 3) as usize];
    input.read_exact(&mut rgb)?;
    Ok(Pixels { width, height, rgb })
}
fn decoder(path: &Path, tile: bool) -> io::Result<Child> {
    let mut cmd = Command::new(path);
    super::tools::local(&mut cmd);
    if tile {
        cmd.args(["-filter_threads", "1"]);
    }
    cmd.args([
        "-nostdin",
        "-loglevel",
        "error",
        "-threads",
        if tile { "1" } else { "2" },
        "-flags",
        "low_delay",
        "-probesize",
        "32768",
        "-analyzeduration",
        "0",
        "-f",
        "h264",
        "-i",
        "pipe:0",
        "-an",
    ]);
    if tile {
        cmd.args([
            "-vf",
            "scale=w='min(960,iw)':h='min(960,ih)':force_original_aspect_ratio=decrease:flags=bilinear",
        ]);
    }
    cmd.args([
        "-fps_mode",
        "passthrough",
        "-pix_fmt",
        "rgb24",
        "-c:v",
        "ppm",
        "-f",
        "image2pipe",
        "pipe:1",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .spawn()
}
type Result<T> = std::result::Result<T, &'static str>;
pub type Output = Result<(Pixels, Arc<Session>, Instant)>;
type Slot = Arc<Mutex<Option<Output>>>;
// Dropping Stream signals shutdown but the decoder and ADB socket close asynchronously.
static STREAMS: std::sync::LazyLock<Mutex<std::collections::BTreeMap<String, usize>>> =
    std::sync::LazyLock::new(Default::default);
pub(super) struct Registration(String);
impl Registration {
    pub(super) fn new(serial: &str) -> Self {
        *STREAMS
            .lock()
            .unwrap()
            .entry(serial.to_owned())
            .or_default() += 1;
        Self(serial.to_owned())
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        let mut streams = STREAMS.lock().unwrap();
        if let Some(count) = streams.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                streams.remove(&self.0);
            }
        }
    }
}
pub(super) fn active(serial: &str) -> bool {
    STREAMS.lock().unwrap().contains_key(serial)
}

type Channel = Arc<Mutex<Option<Arc<droidhub_core::usb::inspector::Control>>>>;
pub struct Stream {
    repaint: egui::Context,
    channel: Channel,
    slot: Slot,
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Stream {
    pub fn start(serial: String, tid: String, ctx: egui::Context) -> Self {
        Self::spawn(serial, tid, ctx, false)
    }
    pub fn tile(serial: String, tid: String, ctx: egui::Context) -> Self {
        Self::spawn(serial, tid, ctx, true)
    }
    fn spawn(serial: String, tid: String, ctx: egui::Context, tile: bool) -> Self {
        let slot = Slot::default();
        let send = slot.clone();
        let (stop, rx) = mpsc::channel();
        let registration = Registration::new(&serial);
        let channel = Channel::default();
        let worker_channel = channel.clone();
        let repaint = ctx.clone();
        let worker = thread::spawn(move || {
            let _registration = registration;
            if let Err(e) = run(&serial, &tid, &send, &rx, &ctx, tile, &worker_channel) {
                *send.lock().unwrap() = Some(Err(e));
                ctx.request_repaint();
            }
        });
        Self {
            repaint,
            channel,
            slot,
            stop,
            worker: Some(worker),
        }
    }
    pub fn repaint_context(&self) -> egui::Context {
        self.repaint.clone()
    }
    pub fn control(&self) -> Option<Arc<droidhub_core::usb::inspector::Control>> {
        self.channel.lock().ok()?.clone()
    }
    pub fn take(&self) -> Option<Output> {
        self.slot.lock().unwrap().take()
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        if let Some(control) = self.control() {
            control.close();
        }
        let _ = self.stop.send(());
        if let Some(worker) = self.worker.take() {
            thread::spawn(move || {
                let _ = worker.join();
            });
        }
    }
}
fn run(
    serial: &str,
    tid: &str,
    slot: &Slot,
    rx: &mpsc::Receiver<()>,
    ctx: &egui::Context,
    tile: bool,
    channel: &Channel,
) -> Result<()> {
    let files = if tile {
        None
    } else {
        super::tools::inspector_files()
    };
    let path = match files.as_ref().and_then(|f| f.decoder.clone()) {
        Some(path) => path,
        None => {
            super::tools::decoder_path(&std::env::var("DROIDHUB_FFMPEG_PATH").unwrap_or_default())
                .map_err(|_| "FFMPEG_MISSING")?
        }
    };
    let controlled = files.is_some();
    let session = Arc::new(Session::open()?);
    let device = Device::new(serial, tid);
    loop {
        if !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            return Ok(());
        }
        let mut socket = if tile {
            device.tile_stream(&session)?
        } else if let Some(files) = &files {
            let (socket, control) = device.inspector(session.clone(), &files.server, || {
                !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty))
            })?;
            *channel.lock().unwrap() = Some(control);
            socket
        } else {
            device.video_stream(&session)?
        };
        if !matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
            return Ok(());
        }
        let shutdown = socket.try_clone().map_err(|_| "VIDEO_FAILED")?;
        let mut child = decoder(&path, tile).map_err(|_| "FFMPEG_MISSING")?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let pump = thread::spawn(move || io::copy(&mut socket, &mut stdin));
        let target = slot.clone();
        let guard = session.clone();
        let paint = ctx.clone();
        let start = Instant::now();
        let (first, received) = mpsc::sync_channel(1);
        let reader = thread::spawn(move || {
            let mut signal = Some(first);
            while let Ok(pixels) = frame(&mut stdout) {
                if guard.check().is_err() {
                    break;
                }
                *target.lock().unwrap() = Some(Ok((pixels, guard.clone(), Instant::now())));
                if let Some(tx) = signal.take() {
                    let _ = tx.send(());
                }
                if !tile {
                    paint.request_repaint();
                }
            }
        });
        let mut started = false;
        let result = loop {
            started |= received.try_recv().is_ok();
            if !started && start.elapsed() > Duration::from_secs(12) {
                break Err("VIDEO_FAILED");
            }
            if !matches!(
                rx.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                break Ok(false);
            }
            if let Err(e) = session.check() {
                break Err(e);
            }
            if reader.is_finished()
                || pump.is_finished()
                || (!controlled && start.elapsed() > Duration::from_secs(185))
            {
                break if !controlled && start.elapsed() >= Duration::from_secs(170) {
                    Ok(true)
                } else {
                    Err("VIDEO_FAILED")
                };
            }
        };
        let _ = shutdown.shutdown(Shutdown::Both);
        let _ = child.kill();
        let _ = child.wait();
        let _ = pump.join();
        let _ = reader.join();
        if !result? {
            return Ok(());
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_boundaries_and_png() {
        let mut input = b"P6\n1 1\n255\n\n\0 P6\n1 1\n255\nabc".as_slice();
        let first = frame(&mut input).unwrap();
        assert_eq!(first.rgb, b"\n\0 ");
        assert_eq!(
            image::load_from_memory(&first.png().unwrap())
                .unwrap()
                .to_rgb8()
                .into_raw(),
            first.rgb
        );
        assert_eq!(frame(&mut input).unwrap().rgb, b"abc");
        assert!(input.is_empty());
    }
    #[test]
    fn rejects_bad_video() {
        for bytes in [
            "P6 0 1 255 ",
            "P6 8000 8000 255 ",
            "P6 1 1 255 ab",
            "P6 4294967295 3 255 ",
            "P3 1 1 255 abc",
            "P6 1 1 65535 abc",
        ] {
            assert!(frame(&mut bytes.as_bytes()).is_err())
        }
    }
    #[test]
    fn ffmpeg_roundtrip_when_configured() {
        use std::io::Write;
        let Some(bin) = std::env::var_os("DROIDHUB_TEST_FFMPEG") else {
            return;
        };
        let raw = Command::new(&bin)
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=30",
                "-frames:v",
                "30",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-f",
                "h264",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(raw.status.success());
        thread::scope(|scope| {
            for tile in [false, true, true] {
                let bin = &bin;
                let bytes = &raw.stdout;
                scope.spawn(move || {
                    let mut child = decoder(Path::new(bin), tile).unwrap();
                    let mut stdin = child.stdin.take().unwrap();
                    let writer = scope.spawn(move || stdin.write_all(bytes).unwrap());
                    let mut input = BufReader::new(child.stdout.take().unwrap());
                    for _ in 0..30 {
                        let f = frame(&mut input).unwrap();
                        assert_eq!(
                            (f.width, f.height),
                            if tile { (960, 540) } else { (1280, 720) }
                        )
                    }
                    writer.join().unwrap();
                    assert!(child.wait().unwrap().success());
                });
            }
        });
    }
}

#[test]
fn handoff_waits_for_last_stream_on_this_serial() {
    let s = "fake-video-registration-test";
    let guard = Registration::new(s);
    let second = Registration::new(s);
    assert!(active(s));
    drop(guard);
    assert!(active(s));
    drop(second);
    assert!(!active(s));
}
