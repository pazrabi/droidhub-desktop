//! Живой предпросмотр экрана выбранного USB-устройства.
//!
//! Кадр забирается через `droidhub_core::usb::Device::read_in_session`
//! и декодируется в фоновом потоке. Захват не начинается без явного
//! «Запустить». Одновременно в работе не больше одного кадра, частота
//! около одного кадра в секунду. При смене устройства/транспорта старые
//! кадры отбрасываются, при ошибке предпросмотр останавливается.

use droidhub_core::usb::{Device, Manual, Session};
use eframe::egui::{self, Color32, RichText, TextureOptions};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Предел числа пикселей по заголовку PNG до декодирования.
const MAX_PIXELS: u64 = 24_000_000;
/// Максимальная сторона миниатюры.
const MAX_THUMB: u32 = 1080;
/// Не чаще одного захвата в секунду.
const CAPTURE_INTERVAL: Duration = Duration::from_secs(1);
/// Период опроса готового кадра.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

const BAD_FRAME: &str = "FRAME_INVALID";
const TOO_LARGE: &str = "FRAME_TOO_LARGE";
const STOPPED: &str = "VIEWER_STOPPED";

struct Gesture {
    rect: egui::Rect,
    start: (u32, u32),
    size: (u32, u32),
    at: Instant,
    guard: Arc<Session>,
}
struct Request {
    token: u64,
    serial: String,
    transport: String,
}

struct Reply {
    at: Instant,
    token: u64,
    frame: Result<Frame, &'static str>,
}

struct Frame {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    original: Vec<u8>,
    guard: Option<Arc<Session>>,
}

#[derive(Default)]
pub struct Viewer {
    started: bool,
    live: bool,
    stream: Option<super::video::Stream>,
    pixels: Option<super::video::Pixels>,
    frame_count: u32,
    fps: u32,
    sample: Option<Instant>,
    png: Vec<u8>,
    guard: Option<Arc<Session>>,
    destination: String,
    text: String,
    link: String,
    package: String,
    taps: bool,
    drag: Option<Gesture>,
    notice: String,
    action: Option<Receiver<(u64, String)>>,
    serial: Option<String>,
    transport: Option<String>,
    /// Поколение выбора: ответы с чужим токеном отбрасываются.
    generation: u64,
    pending: Option<u64>,
    last_request: Option<Instant>,
    frame_at: Option<Instant>,
    error: Option<&'static str>,
    texture: Option<egui::TextureHandle>,
    request_tx: Option<SyncSender<Request>>,
    reply_rx: Option<Receiver<Reply>>,
    _worker: Option<JoinHandle<()>>,
}

impl Viewer {
    pub fn show(&mut self, ui: &mut egui::Ui, selected: &BTreeMap<String, String>) {
        self.reconcile(selected);
        self.expire_frame();
        if self.started && self.live {
            self.live_frame(ui.ctx())
        } else {
            self.poll(ui.ctx());
        }
        self.expire_frame();
        self.controls(ui, selected);
        self.inspector(ui);
        self.schedule();
        self.preview(ui, selected);
        if self.started {
            ui.ctx().request_repaint_after(POLL_INTERVAL);
        }
    }

    /// Приводит выбранное устройство в соответствие с текущим набором.
    fn reconcile(&mut self, selected: &BTreeMap<String, String>) {
        let Some((serial, transport)) = selected.iter().next() else {
            if self.started || self.pending.is_some() {
                self.stop();
            }
            self.serial = None;
            self.transport = None;
            self.texture = None;
            self.png.clear();
            self.guard = None;
            self.notice.clear();
            self.error = None;
            return;
        };
        let kept = self
            .serial
            .as_ref()
            .filter(|serial| selected.contains_key(*serial));
        match kept {
            Some(serial) => {
                let transport = selected
                    .get(serial)
                    .cloned()
                    .unwrap_or_else(|| transport.clone());
                if self.transport.as_deref() != Some(transport.as_str()) {
                    self.select(serial.clone(), transport);
                }
            }
            None => self.select(serial.clone(), transport.clone()),
        }
    }

    fn select(&mut self, serial: String, transport: String) {
        if self.serial.as_deref() == Some(serial.as_str())
            && self.transport.as_deref() == Some(transport.as_str())
        {
            return;
        }
        self.serial = Some(serial);
        self.transport = Some(transport);
        self.invalidate();
    }

    /// Сбрасывает показанный кадр и помечает ответы прошлого выбора stale.
    fn invalidate(&mut self) {
        self.stream = None;
        self.clear_frame();
        self.generation = self.generation.wrapping_add(1);
        self.error = None;
    }

    fn expire_frame(&mut self) {
        if self.frame_at.is_some_and(|at| !frame_fresh(at, self.live)) {
            self.clear_frame();
        }
    }

    fn clear_frame(&mut self) {
        self.frame_at = None;
        self.pixels = None;
        self.sample = None;
        self.fps = 0;
        self.frame_count = 0;
        self.text.clear();
        self.link.clear();
        self.package.clear();
        self.taps = false;
        self.drag = None;
        self.texture = None;
        self.png.clear();
        self.guard = None;
        self.notice.clear();
    }

    fn start(&mut self) {
        if !self.live && self.request_tx.is_none() {
            let (request_tx, requests) = mpsc::sync_channel::<Request>(1);
            let (replies, reply_rx) = mpsc::channel::<Reply>();
            let worker = thread::spawn(move || worker_loop(requests, replies));
            self.request_tx = Some(request_tx);
            self.reply_rx = Some(reply_rx);
            self._worker = Some(worker);
        }
        self.started = true;
        self.pending = None;
        self.last_request = None;
        self.error = None;
        self.generation = self.generation.wrapping_add(1);
    }

    fn stop(&mut self) {
        self.invalidate();
        self.started = false;
        self.pending = None;
        self.last_request = None;
        self.generation = self.generation.wrapping_add(1);
    }

    fn schedule(&mut self) {
        if self.live || !self.started || self.pending.is_some() {
            return;
        }
        if self
            .last_request
            .is_some_and(|at| at.elapsed() < CAPTURE_INTERVAL)
        {
            return;
        }
        let (Some(serial), Some(transport)) = (self.serial.clone(), self.transport.clone()) else {
            return;
        };
        let token = self.generation;
        let request = Request {
            token,
            serial,
            transport,
        };
        let Some(sender) = self.request_tx.as_ref() else {
            self.started = false;
            self.error = Some(STOPPED);
            return;
        };
        match sender.try_send(request) {
            Ok(()) => {
                self.pending = Some(token);
                self.last_request = Some(Instant::now());
            }
            Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => {
                self.started = false;
                self.error = Some(STOPPED);
            }
        }
    }

    fn live_frame(&mut self, ctx: &egui::Context) {
        let (Some(s), Some(t)) = (&self.serial, &self.transport) else {
            return;
        };
        let stream = self
            .stream
            .get_or_insert_with(|| super::video::Stream::start(s.clone(), t.clone(), ctx.clone()));
        let Some(result) = stream.take() else { return };
        match result {
            Ok((pixels, guard, decoded)) => {
                self.frame_at = Some(decoded);
                let image = egui::ColorImage::from_rgb(
                    [pixels.width as usize, pixels.height as usize],
                    &pixels.rgb,
                );
                if let Some(texture) = &mut self.texture {
                    texture.set(image, TextureOptions::LINEAR)
                } else {
                    self.texture = Some(ctx.load_texture("live-usb", image, TextureOptions::LINEAR))
                }
                self.guard = Some(guard);
                self.pixels = Some(pixels);
                self.frame_count += 1;
                let start = self.sample.get_or_insert_with(Instant::now);
                if start.elapsed() >= Duration::from_secs(1) {
                    self.fps =
                        (self.frame_count as f32 / start.elapsed().as_secs_f32()).round() as u32;
                    self.frame_count = 0;
                    *start = Instant::now();
                }
            }
            Err(e) => {
                self.stop();
                self.error = Some(e);
            }
        }
    }
    fn poll(&mut self, ctx: &egui::Context) {
        let Some(receiver) = self.reply_rx.as_ref() else {
            return;
        };
        let mut replies = Vec::new();
        while let Ok(reply) = receiver.try_recv() {
            replies.push(reply);
        }
        for reply in replies {
            if self.pending != Some(reply.token) {
                continue;
            }
            self.pending = None;
            if reply.token != self.generation {
                continue;
            }
            match reply.frame {
                Ok(frame) => {
                    self.frame_at = Some(reply.at);
                    self.png = frame.original;
                    self.guard = frame.guard;
                    let image = egui::ColorImage::from_rgba_unmultiplied(
                        [frame.width as usize, frame.height as usize],
                        &frame.rgba,
                    );
                    self.texture = Some(ctx.load_texture(
                        format!("droidhub-viewer-{}", reply.token),
                        image,
                        TextureOptions::LINEAR,
                    ));
                    self.error = None;
                }
                Err(code) => {
                    self.stop();
                    self.error = Some(code);
                }
            }
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui, selected: &BTreeMap<String, String>) {
        let mut pick = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Устройство:").strong());
            if selected.len() > 1 {
                let current = self.serial.clone().unwrap_or_default();
                egui::ComboBox::from_id_salt("droidhub-viewer-device")
                    .selected_text(current)
                    .show_ui(ui, |ui| {
                        for serial in selected.keys() {
                            let active = self.serial.as_deref() == Some(serial.as_str());
                            if ui.selectable_label(active, serial).clicked() {
                                pick = Some(serial.clone());
                            }
                        }
                    });
            } else if let Some(serial) = self.serial.as_deref() {
                ui.label(serial);
            } else {
                ui.weak("не выбрано");
            }
            ui.separator();
            ui.add_enabled_ui(!self.started, |ui| {
                ui.selectable_value(&mut self.live, false, "Кадры");
                ui.selectable_value(&mut self.live, true, "Видео H.264");
            });
            if self.live && self.started {
                ui.label(format!("{} FPS", self.fps));
            }
            if self.started {
                if ui.button("Остановить").clicked() {
                    self.stop();
                }
            } else if ui.button("Запустить").clicked() {
                self.start();
            }
            if self.started && ui.button("Перезапустить").clicked() {
                self.stop();
                self.start();
            }
        });
        if let Some(serial) = pick {
            if let Some(transport) = selected.get(&serial) {
                self.select(serial, transport.clone());
            }
        }
    }

    fn send(&mut self, command: Manual) {
        if self.action.is_some() {
            return;
        }
        let (Some(serial), Some(tid)) = (self.serial.clone(), self.transport.clone()) else {
            return;
        };
        let Some(guard) = self.guard.clone() else {
            return;
        };
        let generation = self.generation;
        let (tx, rx) = mpsc::channel();
        self.action = Some(rx);
        self.notice = "Отправка…".into();
        thread::spawn(move || {
            let outcome = Device::new(&serial, &tid).manual(
                command,
                &super::history::storage_dir().join("device-input"),
                &guard,
            );
            let text = match outcome {
                Ok(()) => "Команда выполнена".into(),
                Err("INPUT_OUTCOME_UNKNOWN") => {
                    "Сверьте состояние телефона перед следующей командой".into()
                }
                Err("INPUT_BUSY_OR_PENDING") => {
                    "Закройте окно scrcpy или проверьте незавершённую команду".into()
                }
                Err("INVALID_TEXT") => {
                    "Введите до 512 печатных ASCII-символов без апострофа и %s".into()
                }
                Err("INVALID_URL") => "Укажите HTTP или HTTPS без логина и пароля".into(),
                Err(e) => format!("Ошибка USB · {e}"),
            };
            let _ = tx.send((generation, text));
        });
    }
    fn inspector(&mut self, ui: &mut egui::Ui) {
        if let Some(rx) = &self.action {
            match rx.try_recv() {
                Ok((generation, text)) => {
                    if generation == self.generation {
                        self.notice = text
                    }
                    self.action = None
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.action = None;
                    self.notice = "Команда прервана".into()
                }
                Err(_) => ui.ctx().request_repaint_after(POLL_INTERVAL),
            }
        }
        let (Some(_), Some(_)) = (&self.serial, &self.transport) else {
            return;
        };
        if self.started && self.texture.is_some() {
            ui.horizontal_wrapped(|ui| {
                for (title, key) in [
                    ("Назад", 4),
                    ("Домой", 3),
                    ("Недавние", 187),
                    ("Питание", 26),
                    ("Enter", 66),
                    ("Громк. +", 24),
                    ("Громк. −", 25),
                ] {
                    if ui
                        .add_enabled(self.action.is_none(), egui::Button::new(title))
                        .clicked()
                    {
                        self.send(Manual::Key(key));
                    }
                }
            });
            ui.checkbox(
                &mut self.taps,
                "Передавать нажатия и свайпы по кадру на выбранный телефон",
            );
            ui.collapsing("Текст, ссылки и приложения", |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.package)
                            .hint_text("Пакет, например com.android.settings"),
                    );
                    if ui
                        .add_enabled(
                            self.action.is_none()
                                && droidhub_core::usb::valid_package(&self.package),
                            egui::Button::new("Открыть приложение"),
                        )
                        .clicked()
                    {
                        self.send(Manual::Launch(self.package.clone()));
                    }
                });
                ui.weak("Ввод ASCII для открытого поля. Не вводите пароли.");
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut self.text);
                    if ui
                        .add_enabled(
                            self.action.is_none() && droidhub_core::usb::valid_text(&self.text),
                            egui::Button::new("Отправить текст"),
                        )
                        .clicked()
                    {
                        let text = std::mem::take(&mut self.text);
                        self.send(Manual::Text(text))
                    }
                });
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut self.link);
                    if ui
                        .add_enabled(
                            self.action.is_none()
                                && droidhub_core::usb::checked_url(self.link.trim()).is_ok(),
                            egui::Button::new("Открыть URL"),
                        )
                        .clicked()
                    {
                        let link = std::mem::take(&mut self.link);
                        self.send(Manual::Open(link.trim().to_owned()))
                    }
                });
            });
            ui.collapsing("Сохранить кадр PNG", |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.destination)
                        .desired_width(460.)
                        .hint_text("Полный путь к новому файлу .png"),
                );
                if ui.button("Сохранить показанный кадр").clicked() {
                    let saved = {
                        let path = std::path::Path::new(self.destination.trim());
                        match &self.pixels {
                            Some(f) => f.png().and_then(|bytes| save_png(path, &bytes)),
                            None => save_png(path, &self.png),
                        }
                        .is_ok()
                    };
                    self.notice = if saved {
                        "Кадр сохранён"
                    } else {
                        "Проверьте путь .png и убедитесь, что файл ещё не существует"
                    }
                    .into();
                }
            });
        }
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
    }

    fn preview(&mut self, ui: &mut egui::Ui, selected: &BTreeMap<String, String>) {
        ui.separator();
        if let Some(code) = self.error {
            ui.colored_label(Color32::LIGHT_RED, message(code));
        }
        if selected.is_empty() {
            ui.weak("Устройство не выбрано.");
            return;
        }
        let Some(texture) = self.texture.as_ref() else {
            if self.started {
                ui.weak("Ожидание кадра…");
            } else {
                ui.weak("Предпросмотр остановлен.");
            }
            return;
        };
        let size = texture.size_vec2();
        let available = ui.available_size();
        let scale = if available.x > 1.0 && available.y > 1.0 {
            (available.x / size.x).min(available.y / size.y).min(1.0)
        } else {
            1.0
        };
        let target = egui::vec2((size.x * scale).max(1.0), (size.y * scale).max(1.0));
        let response = ui.add(
            egui::Image::new(egui::load::SizedTexture::from_handle(texture))
                .fit_to_exact_size(target)
                .sense(if self.taps {
                    egui::Sense::click_and_drag()
                } else {
                    egui::Sense::hover()
                }),
        );
        if !self.taps || self.action.is_some() {
            self.drag = None;
            return;
        }
        let Ok(size) = self
            .pixels
            .as_ref()
            .map_or_else(|| png_size(&self.png), |p| Ok((p.width, p.height)))
        else {
            return;
        };
        if response.drag_started() {
            self.drag = None;
            if let Some(start) = ui
                .input(|i| i.pointer.press_origin())
                .and_then(|p| map_point(response.rect, p, size))
            {
                if let Some(guard) = self.guard.clone() {
                    self.drag = Some(Gesture {
                        rect: response.rect,
                        start,
                        guard,
                        size,
                        at: Instant::now(),
                    });
                }
            }
        }
        let end = response
            .interact_pointer_pos()
            .and_then(|p| map_point(response.rect, p, size));
        if response.drag_stopped() {
            if let (Some(d), Some((x, y))) = (self.drag.take(), end) {
                if d.rect == response.rect && d.size == size && d.guard.check().is_ok() {
                    self.send(Manual::Swipe(
                        d.start.0,
                        d.start.1,
                        x,
                        y,
                        d.at.elapsed().as_millis().clamp(50, 2000) as u32,
                    ));
                }
            }
        } else if response.clicked() {
            if let Some((x, y)) = end {
                self.send(Manual::Tap(x, y))
            }
        }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        // Закрываем очередь: поток завершит текущий кадр и выйдет сам.
        self.request_tx = None;
        self.reply_rx = None;
        self._worker = None;
    }
}

fn worker_loop(requests: Receiver<Request>, replies: mpsc::Sender<Reply>) {
    for request in requests {
        let at = Instant::now();
        let frame = (|| {
            let session = Session::open()?;
            let bytes = capture(&request.serial, &request.transport, &session)?;
            let mut f = decode_thumbnail(&bytes)?;
            session.check()?;
            f.guard = Some(Arc::new(session));
            f.original = bytes;
            Ok(f)
        })();
        if replies
            .send(Reply {
                at,
                token: request.token,
                frame,
            })
            .is_err()
        {
            break;
        }
    }
}

fn capture(serial: &str, transport: &str, session: &Session) -> Result<Vec<u8>, &'static str> {
    Device::new(serial, transport).read_in_session("frame", &Value::Null, Some(session))
}

/// Размер из заголовка PNG (IHDR) без декодирования тела.
pub(super) fn png_size(bytes: &[u8]) -> Result<(u32, u32), &'static str> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if bytes.len() < 24 || bytes[..8] != SIGNATURE[..] {
        return Err(BAD_FRAME);
    }
    if u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) != 13
        || bytes[12..16] != b"IHDR"[..]
    {
        return Err(BAD_FRAME);
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return Err(BAD_FRAME);
    }
    Ok((width, height))
}

fn decode_thumbnail(bytes: &[u8]) -> Result<Frame, &'static str> {
    decode_sized(bytes, MAX_THUMB)
}
fn decode_sized(bytes: &[u8], limit: u32) -> Result<Frame, &'static str> {
    let (width, height) = png_size(bytes)?;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(TOO_LARGE);
    }
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .map_err(|_| BAD_FRAME)?
        .to_rgba8();
    let (target_width, target_height) = target_size(image.width(), image.height(), limit);
    let image = if (target_width, target_height) != (image.width(), image.height()) {
        image::imageops::resize(
            &image,
            target_width,
            target_height,
            image::imageops::FilterType::Triangle,
        )
    } else {
        image
    };
    Ok(Frame {
        width: target_width,
        height: target_height,
        rgba: image.into_raw(),
        original: Vec::new(),
        guard: None,
    })
}

/// Вписывает размер в квадрат `limit`, сохраняя пропорции и не увеличивая.
fn target_size(width: u32, height: u32, limit: u32) -> (u32, u32) {
    if width <= limit && height <= limit {
        return (width.max(1), height.max(1));
    }
    let (width, height) = (u64::from(width), u64::from(height));
    let limit = u64::from(limit);
    if width >= height {
        let scaled = ((height * limit + width / 2) / width).max(1);
        (limit as u32, scaled as u32)
    } else {
        let scaled = ((width * limit + height / 2) / height).max(1);
        (scaled as u32, limit as u32)
    }
}

fn message(code: &'static str) -> &'static str {
    match code {
        "FFMPEG_MISSING" => "FFmpeg не найден. Укажите DROIDHUB_FFMPEG_PATH или выберите «Кадры».",
        "VIDEO_FAILED" => {
            "Видеопоток прерван. Проверьте поддержку screenrecord и FFmpeg или выберите «Кадры»."
        }
        "TIMEOUT" => "Истекло время ожидания кадра.",
        "USB_DISCONNECTED" => "Устройство отключено.",
        "USB_SESSION_CHANGED" => "Сессия USB изменилась. Запустите предпросмотр заново.",
        "ADB_UNAUTHORIZED" => "Устройство не авторизовано.",
        TOO_LARGE => "Кадр слишком большой.",
        BAD_FRAME => "Не удалось прочитать кадр.",
        STOPPED => "Фоновый поток предпросмотра остановлен.",
        _ => "Не удалось получить кадр.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};

    fn encode_png(width: u32, height: u32) -> Vec<u8> {
        let data = vec![0u8; width as usize * height as usize * 4];
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(&data, width, height, ExtendedColorType::Rgba8)
            .expect("encode");
        out
    }

    #[test]
    fn save_full_frame_never_replaces_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("frame.png");
        let bytes = encode_png(20, 30);
        save_png(&target, &bytes).unwrap();
        assert!(save_png(&target, &encode_png(10, 10)).is_err());
        assert_eq!(std::fs::read(target).unwrap(), bytes);
        assert!(save_png(&dir.path().join("empty.png"), &[]).is_err());
    }
    fn header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes
    }

    #[test]
    fn reads_png_header() {
        assert_eq!(png_size(&encode_png(4, 3)), Ok((4, 3)));
    }

    #[test]
    fn rejects_non_png() {
        assert_eq!(png_size(b"not a png at all"), Err(BAD_FRAME));
        assert_eq!(png_size(&[]), Err(BAD_FRAME));
        let mut broken = header(10, 10);
        broken[12..16].copy_from_slice(b"IDAT");
        assert_eq!(png_size(&broken), Err(BAD_FRAME));
        assert_eq!(png_size(&header(0, 10)), Err(BAD_FRAME));
    }

    #[test]
    fn caps_pixels_before_decoding() {
        assert_eq!(decode_thumbnail(&header(6001, 4000)).err(), Some(TOO_LARGE));
        // Ровно 24 млн пикселей пропускаются к декодированию тела.
        assert_eq!(decode_thumbnail(&header(6000, 4000)).err(), Some(BAD_FRAME));
    }

    #[test]
    fn rejects_broken_body_after_header() {
        let bytes = encode_png(8, 8);
        assert_eq!(decode_thumbnail(&bytes[..24]).err(), Some(BAD_FRAME));
    }

    #[test]
    fn keeps_small_frames_untouched() {
        assert_eq!(target_size(500, 400, MAX_THUMB), (500, 400));
        assert_eq!(target_size(1080, 1080, MAX_THUMB), (1080, 1080));
    }

    #[test]
    fn fits_large_frames_into_square() {
        assert_eq!(target_size(2160, 1080, MAX_THUMB), (1080, 540));
        assert_eq!(target_size(3000, 100, MAX_THUMB), (1080, 36));
        assert_eq!(target_size(100, 3000, MAX_THUMB), (36, 1080));
    }

    #[test]
    fn decodes_thumbnail_within_limit() {
        let frame = decode_thumbnail(&encode_png(1600, 800)).expect("frame");
        assert_eq!((frame.width, frame.height), (1080, 540));
        assert_eq!(frame.rgba.len(), 1080 * 540 * 4);
    }

    #[test]
    fn viewer_starts_idle() {
        let viewer = Viewer::default();
        assert!(!viewer.started);
        assert!(viewer.texture.is_none());
        assert!(viewer.pending.is_none());
        assert!(viewer.error.is_none());
        assert!(viewer.request_tx.is_none());
    }

    #[test]
    fn messages_cover_known_codes() {
        for code in [
            "TIMEOUT",
            "USB_DISCONNECTED",
            "USB_SESSION_CHANGED",
            "ADB_UNAUTHORIZED",
            TOO_LARGE,
            BAD_FRAME,
            STOPPED,
            "OTHER",
        ] {
            assert!(!message(code).is_empty());
        }
    }
}

#[derive(Default)]
pub struct Wall {
    live: bool,
    streams: BTreeMap<String, super::video::Stream>,
    updated: BTreeMap<String, Instant>,
    next_start: Option<Instant>,
    next_draw: Option<Instant>,
    broadcast: bool,
    text: String,
    link: String,
    confirm_power: bool,
    capture_alive: Arc<()>,
    gesture: Option<WallGesture>,
    frames: BTreeMap<String, TargetFrame>,
    group_reply: Option<Receiver<BTreeMap<String, String>>>,
    results: BTreeMap<String, String>,
    alive: std::sync::Arc<()>,
    active: BTreeMap<String, String>,
    images: BTreeMap<String, Result<egui::TextureHandle, &'static str>>,
    replies: Option<Receiver<TileReply>>,
}
type TileReply = (String, Instant, Result<Frame, &'static str>);

fn frame_fresh(at: Instant, live: bool) -> bool {
    at.elapsed() < Duration::from_secs(if live { 5 } else { 15 })
}

#[derive(Clone)]
struct TargetFrame {
    session: Arc<Session>,
    size: (u32, u32),
    at: Instant,
}
struct WallGesture {
    source: String,
    rect: egui::Rect,
    origin: egui::Pos2,
    at: Instant,
    sizes: BTreeMap<String, (u32, u32)>,
}
impl WallGesture {
    fn finish(
        self,
        source: &str,
        rect: egui::Rect,
        end: egui::Pos2,
        sizes: &BTreeMap<String, (u32, u32)>,
    ) -> Option<GroupCommand> {
        if self.source != source
            || self.rect != rect
            || !rect.contains(end)
            || !rect.contains(self.origin)
            || !rect.is_positive()
            || self.sizes != *sizes
        {
            return None;
        }
        let relative = |p: egui::Pos2| (p - rect.min) / rect.size();
        Some(GroupCommand::Swipe(
            relative(self.origin),
            relative(end),
            self.at.elapsed().as_millis().clamp(50, 2000) as u32,
        ))
    }
}
enum GroupCommand {
    Text(String),
    Open(String),
    Key(u8),
    Tap(f32, f32),
    Swipe(egui::Vec2, egui::Vec2, u32),
}
impl GroupCommand {
    fn action(&self, size: (u32, u32)) -> Option<Manual> {
        let point = |x, y| {
            map_point(
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                egui::pos2(x, y),
                size,
            )
        };
        match *self {
            Self::Text(ref text) => {
                droidhub_core::usb::valid_text(text).then(|| Manual::Text(text.clone()))
            }
            Self::Open(ref url) => droidhub_core::usb::checked_url(url)
                .ok()
                .map(|_| Manual::Open(url.clone())),
            Self::Key(k) => Some(Manual::Key(k)),
            Self::Tap(x, y) => {
                let (x, y) = point(x, y)?;
                Some(Manual::Tap(x, y))
            }
            Self::Swipe(a, b, ms) => {
                let (x, y) = point(a.x, a.y)?;
                let (u, v) = point(b.x, b.y)?;
                Some(Manual::Swipe(x, y, u, v, ms))
            }
        }
    }
}
fn tile_matches((tw, th): (u32, u32), (w, h): (u32, u32)) -> bool {
    // FFmpeg rounds the shorter edge to a whole pixel.
    w > 0
        && h > 0
        && tw > 0
        && th > 0
        && u64::from(w) * u64::from(h) <= MAX_PIXELS
        && (u64::from(tw) * u64::from(h)).abs_diff(u64::from(th) * u64::from(w))
            <= u64::from(w.max(h))
}
impl Wall {
    fn fresh(&self) -> bool {
        (self.live || self.replies.is_some())
            && !self.active.is_empty()
            && self.active.keys().all(|s| {
                self.frames
                    .get(s)
                    .is_some_and(|f| frame_fresh(f.at, self.live))
            })
    }
    fn disarm(&mut self) {
        self.broadcast = false;
        self.text.clear();
        self.link.clear();
        self.confirm_power = false;
        self.gesture = None;
        self.alive = Default::default();
    }
    fn send_group(&mut self, command: GroupCommand) {
        if !self.broadcast
            || self.group_reply.is_some()
            || !self.fresh()
            || !(2..=20).contains(&self.active.len())
        {
            return;
        }
        self.confirm_power = false;
        let targets = self.active.clone();
        let frames = self.frames.clone();
        let live = self.live;
        let (tx, rx) = mpsc::channel();
        let active = Arc::downgrade(&self.alive);
        self.group_reply = Some(rx);
        self.results.clear();
        thread::spawn(move || {
            let command = &command;
            let mut replies = BTreeMap::new();
            for batch in targets.iter().collect::<Vec<_>>().chunks(4) {
                if active.upgrade().is_none() {
                    return;
                }
                thread::scope(|scope| {
                    let mut workers = vec![];
                    for &(serial, tid) in batch {
                        let frame = frames.get(serial);
                        let current = active.clone();
                        workers.push((
                            serial,
                            scope.spawn(move || {
                                let f = frame.ok_or("Нет кадра")?;
                                if !frame_fresh(f.at, live) {
                                    return Err("Устаревший кадр");
                                }
                                f.session.check()?;
                                let size = if (live && matches!(command, GroupCommand::Tap(..)))
                                    || matches!(command, GroupCommand::Swipe(..))
                                {
                                    let actual = png_size(&capture(serial, tid, &f.session)?)?;
                                    if (live && !tile_matches(f.size, actual))
                                        || (!live && f.size != actual)
                                    {
                                        return Err("Размер экрана изменился");
                                    }
                                    actual
                                } else {
                                    f.size
                                };
                                if current.upgrade().is_none() || !frame_fresh(f.at, live) {
                                    return Err("Передача остановлена");
                                }
                                f.session.check()?;
                                Device::new(serial, tid).manual(
                                    command.action(size).ok_or("Недопустимая позиция")?,
                                    &super::history::storage_dir().join("device-input"),
                                    &f.session,
                                )
                            }),
                        ));
                    }
                    for (s, worker) in workers {
                        let text = match worker.join() {
                            Ok(Ok(())) => "Выполнено",
                            Ok(Err("INPUT_BUSY_OR_PENDING")) => "Занят или нужна сверка",
                            Ok(Err("INPUT_OUTCOME_UNKNOWN")) => "Нужна сверка",
                            Ok(Err(e)) => e,
                            Err(_) => "Ошибка",
                        };
                        replies.insert(s.clone(), text.to_owned());
                    }
                });
            }
            let _ = tx.send(replies);
        });
    }

    fn reconcile(&mut self, selected: &BTreeMap<String, String>) {
        if self.active != *selected {
            *self = Self::default();
        }
    }
    fn begin(&mut self, selected: &BTreeMap<String, String>) {
        let (tx, rx) = mpsc::sync_channel(2);
        self.active = selected.clone();
        self.replies = Some(rx);
        for lane in 0..2 {
            let targets: Vec<_> = selected
                .iter()
                .skip(lane)
                .step_by(2)
                .map(|(s, t)| (s.clone(), t.clone()))
                .collect();
            if targets.is_empty() {
                continue;
            }
            let tx = tx.clone();
            let active = Arc::downgrade(&self.capture_alive);
            thread::spawn(move || {
                let session = droidhub_core::usb::Session::open().map(Arc::new);
                for (s, t) in targets.iter().cycle() {
                    if active.upgrade().is_none() {
                        return;
                    }
                    let at = Instant::now();
                    let result = (|| {
                        let guard = session.as_ref().map_err(|e| *e)?;
                        guard.check()?;
                        let bytes = capture(s, t, guard)?;
                        guard.check()?;
                        let mut f = decode_sized(&bytes, 320)?;
                        f.guard = Some(guard.clone());
                        f.original = bytes[..24].to_vec();
                        Ok(f)
                    })();
                    let failed = result.is_err();
                    if tx.send((s.clone(), at, result)).is_err() || failed {
                        return;
                    }
                    thread::sleep(Duration::from_millis(650));
                }
            });
        }
    }
    fn queued(&self) -> Option<String> {
        self.active
            .keys()
            .find(|s| !self.streams.contains_key(*s) && !self.images.contains_key(*s))
            .cloned()
    }
    fn failure(&mut self, s: &str, e: &'static str) {
        self.disarm();
        self.frames.remove(s);
        self.streams.remove(s);
        self.updated.remove(s);
        self.images.insert(s.into(), Err(e));
    }
    fn stop_capture(&mut self) {
        self.images.clear();
        self.frames.clear();
        self.replies = None;
        self.capture_alive = Default::default();
        self.disarm();
    }
    fn poll_tiles(&mut self, ui: &mut egui::Ui) {
        if let Some(rx) = &self.replies {
            loop {
                let (s, at, result) = match rx.try_recv() {
                    Ok(reply) => reply,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.stop_capture();
                        break;
                    }
                };
                match result {
                    Ok(f) => {
                        if let (Some(session), Ok(size)) = (f.guard, png_size(&f.original)) {
                            self.frames
                                .insert(s.clone(), TargetFrame { session, size, at });
                        }
                        let color = egui::ColorImage::from_rgba_unmultiplied(
                            [f.width as usize, f.height as usize],
                            &f.rgba,
                        );
                        self.images.insert(
                            s.clone(),
                            Ok(ui.ctx().load_texture(
                                format!("wall-{s}"),
                                color,
                                TextureOptions::LINEAR,
                            )),
                        );
                    }
                    Err(e) => {
                        self.stop_capture();
                        self.images.insert(s, Err(e));
                        break;
                    }
                }
            }
        }
    }
    fn poll_video(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if self.next_start.is_none_or(|t| t <= now) {
            if let Some(s) = self.queued() {
                let tid = self.active[&s].clone();
                self.streams
                    .insert(s.clone(), super::video::Stream::tile(s, tid, ctx.clone()));
                self.next_start = Some(now + Duration::from_millis(200));
            }
        }
        let interval = Duration::from_millis(100);
        if let Some(t) = self.next_draw.filter(|t| *t > now) {
            ctx.request_repaint_after(t - now);
            return;
        }
        self.next_draw = Some(now + interval);
        let mut errors = Vec::new();
        for (s, stream) in &self.streams {
            match stream.take() {
                Some(Ok((pixels, session, decoded))) => {
                    if let Err(e) = session.check() {
                        errors.push((s.clone(), e));
                        continue;
                    }
                    let image = egui::ColorImage::from_rgb(
                        [pixels.width as usize, pixels.height as usize],
                        &pixels.rgb,
                    );
                    if let Some(Ok(texture)) = self.images.get_mut(s) {
                        texture.set(image, TextureOptions::LINEAR);
                    } else {
                        self.images.insert(
                            s.clone(),
                            Ok(ctx.load_texture(
                                format!("tile-{s}"),
                                image,
                                TextureOptions::LINEAR,
                            )),
                        );
                    }
                    self.updated.insert(s.clone(), decoded);
                    self.frames.insert(
                        s.clone(),
                        TargetFrame {
                            session,
                            size: (pixels.width, pixels.height),
                            at: decoded,
                        },
                    );
                }
                Some(Err(e)) => errors.push((s.clone(), e)),
                None => {}
            }
        }
        for (s, e) in errors {
            self.failure(&s, e);
        }
        if !self.streams.is_empty() || self.queued().is_some() {
            ctx.request_repaint_after(interval);
        }
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        selected: &BTreeMap<String, String>,
        organizer: &super::organizer::Organizer,
    ) -> bool {
        self.reconcile(selected);
        if self.active.is_empty() {
            ui.add_enabled_ui((2..=20).contains(&selected.len()), |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Сетка кадров · 2–20 телефонов").clicked() {
                        self.begin(selected);
                    }
                    if ui
                        .button("Видеосетка H.264 · 2–20 телефонов")
                        .on_hover_text("Для каждого телефона запускается FFmpeg.")
                        .clicked()
                    {
                        self.live = true;
                        self.active = selected.clone();
                    }
                });
            });
            if self.active.is_empty() {
                return false;
            }
        }
        if ui.button("Остановить сетку").clicked() {
            *self = Self::default();
            return false;
        }
        if self.broadcast && !self.fresh() {
            self.disarm();
        }
        if self.live {
            self.poll_video(ui.ctx());
            ui.label(format!(
                "Видео · {} из {} · до 10 кадров/с",
                self.updated.len(),
                self.active.len()
            ));
        }
        self.poll_tiles(ui);
        if !self.live && self.replies.is_none() {
            ui.colored_label(
                Color32::LIGHT_RED,
                "Захват остановлен. Проверьте подключение и перезапустите сетку.",
            );
        } else if !self.live {
            ui.ctx().request_repaint_after(POLL_INTERVAL);
        }
        if let Some(rx) = &self.group_reply {
            match rx.try_recv() {
                Ok(results) => {
                    self.results = results;
                    self.group_reply = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.group_reply = None;
                    self.disarm();
                }
                Err(_) => {
                    ui.spinner();
                }
            }
        }
        let fresh = self.fresh();
        if !fresh && self.broadcast {
            self.disarm();
        }
        let ready = fresh && self.group_reply.is_none();
        let mut action = None;
        let count = selected.len();
        if ui
            .add_enabled(
                fresh,
                egui::Checkbox::new(
                    &mut self.broadcast,
                    format!("Передавать команды на все экраны ({count})"),
                ),
            )
            .changed()
            && !self.broadcast
        {
            self.disarm();
        }
        if self.broadcast {
            ui.add_enabled_ui(ready, |ui| {
                ui.weak("Проверьте все экраны перед отправкой команды.");
                ui.horizontal_wrapped(|ui| {
                    for (label, k) in [
                        ("Назад", 4),
                        ("Домой", 3),
                        ("Недавние", 187),
                        ("Enter", 66),
                        ("Громк. +", 24),
                        ("Громк. −", 25),
                    ] {
                        if ui.button(label).clicked() {
                            action = Some(GroupCommand::Key(k));
                        }
                    }
                    if self.confirm_power {
                        if ui
                            .button(format!("Нажать питание на {count} устройствах"))
                            .clicked()
                        {
                            action = Some(GroupCommand::Key(26));
                        }
                        if ui.button("Отмена").clicked() {
                            self.confirm_power = false;
                        }
                    } else if ui.button("Питание…").clicked() {
                        self.confirm_power = true;
                    }
                });
                ui.collapsing(
                    "Текст и ссылки для всей группы",
                    |ui| {
                        ui.weak("Выберите поле на каждом телефоне. Не вводите пароли.");
                        ui.horizontal_wrapped(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.text)
                                    .char_limit(512)
                                    .hint_text("Текст ASCII"),
                            );
                            if ui
                                .add_enabled(
                                    droidhub_core::usb::valid_text(&self.text),
                                    egui::Button::new(format!("Отправить текст на {count}")),
                                )
                                .clicked()
                            {
                                action = Some(GroupCommand::Text(std::mem::take(&mut self.text)));
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.link)
                                    .char_limit(2048)
                                    .hint_text("https://"),
                            );
                            if ui
                                .add_enabled(
                                    droidhub_core::usb::checked_url(self.link.trim()).is_ok(),
                                    egui::Button::new(format!("Открыть URL на {count}")),
                                )
                                .clicked()
                            {
                                action = Some(GroupCommand::Open(self.link.trim().to_owned()));
                                self.link.clear();
                            }
                        });
                    },
                );
            });
        }
        let sizes = || {
            self.frames
                .iter()
                .map(|(s, f)| (s.clone(), f.size))
                .collect::<BTreeMap<_, _>>()
        };
        if !self.broadcast || !ready || self.gesture.as_ref().is_some_and(|g| g.sizes != sizes()) {
            self.gesture = None;
        }
        let mut retry = None;
        let cols = (ui.available_width() / 178.).floor().max(1.) as usize;
        egui::ScrollArea::vertical().id_salt("wall").show(ui, |ui| {
            egui::Grid::new("tiles").num_columns(cols).show(ui, |ui| {
                for (i, s) in selected.keys().enumerate() {
                    ui.allocate_ui(egui::vec2(164., 232.), |ui| {
                        let alias = organizer.alias(s);
                        let title = if alias.is_empty() {
                            s.as_str()
                        } else {
                            alias.as_str()
                        };
                        ui.add(egui::Label::new(title).truncate())
                            .on_hover_text(format!("{title} · {s}"));
                        match self.images.get(s) {
                            Some(Ok(tex)) => {
                                let enabled = self.broadcast && ready;
                                let response = ui.add(
                                    egui::Image::new(tex)
                                        .max_size(egui::vec2(160., 200.))
                                        .sense(if enabled {
                                            egui::Sense::click_and_drag()
                                        } else {
                                            egui::Sense::hover()
                                        }),
                                );
                                if enabled && response.drag_started() {
                                    self.gesture = ui
                                        .input(|i| i.pointer.press_origin())
                                        .filter(|p| response.rect.contains(*p))
                                        .map(|origin| WallGesture {
                                            source: s.clone(),
                                            rect: response.rect,
                                            origin,
                                            at: Instant::now(),
                                            sizes: sizes(),
                                        });
                                }
                                if enabled && response.drag_stopped() {
                                    if let (Some(d), Some(end)) =
                                        (self.gesture.take(), response.interact_pointer_pos())
                                    {
                                        action = d.finish(s, response.rect, end, &sizes());
                                    }
                                } else if enabled && response.clicked() {
                                    if let Some(p) = response.interact_pointer_pos() {
                                        let fraction =
                                            (p - response.rect.min) / response.rect.size();
                                        action = Some(GroupCommand::Tap(fraction.x, fraction.y));
                                    }
                                }
                                if let Some(age) = self
                                    .updated
                                    .get(s)
                                    .map(Instant::elapsed)
                                    .filter(|age| age.as_secs() >= 5)
                                {
                                    ui.colored_label(
                                        Color32::YELLOW,
                                        format!("Кадр {} с назад", age.as_secs()),
                                    );
                                    if ui.small_button("Перезапустить").clicked() {
                                        retry = Some(s.clone());
                                    }
                                }
                                if let Some(result) = self.results.get(s) {
                                    ui.small(result);
                                }
                            }
                            Some(Err(e)) => {
                                ui.label(message(e));
                                if self.live && ui.small_button("Повторить").clicked() {
                                    retry = Some(s.clone());
                                }
                            }
                            None if self.live && !self.streams.contains_key(s) => {
                                ui.weak("В очереди");
                            }
                            None if self.live || self.replies.is_some() => {
                                ui.spinner();
                            }
                            _ => {}
                        }
                    });
                    if (i + 1) % cols == 0 {
                        ui.end_row()
                    }
                }
            });
        });
        if !ui.input(|i| i.pointer.primary_down()) {
            self.gesture = None;
        }
        if let Some(s) = retry {
            self.disarm();
            self.frames.remove(&s);
            self.streams.remove(&s);
            self.images.remove(&s);
            self.updated.remove(&s);
            ui.ctx().request_repaint();
        }
        if let Some(command) = action {
            self.send_group(command)
        }
        true
    }
}
#[test]
fn wall_forgets_previous_transport() {
    let mut wall = Wall {
        active: BTreeMap::from([("a".into(), "1".into())]),
        images: BTreeMap::from([("a".into(), Err(BAD_FRAME))]),
        ..Default::default()
    };
    wall.reconcile(&BTreeMap::from([("a".into(), "2".into())]));
    assert!(wall.active.is_empty() && wall.images.is_empty());
}

fn save_png(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        || png_size(bytes).is_err()
    {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path)?;
    Ok(())
}

fn map_point(rect: egui::Rect, pos: egui::Pos2, (w, h): (u32, u32)) -> Option<(u32, u32)> {
    if !rect.contains(pos) || !rect.is_positive() || w == 0 || h == 0 {
        return None;
    }
    Some((
        (((pos.x - rect.left()) / rect.width() * w as f32) as u32).min(w - 1),
        (((pos.y - rect.top()) / rect.height() * h as f32) as u32).min(h - 1),
    ))
}
#[test]
fn maps_scaled_preview_to_phone() {
    let rect = egui::Rect::from_min_size(egui::pos2(10., 20.), egui::vec2(180., 320.));
    assert_eq!(
        map_point(rect, rect.center(), (1080, 1920)),
        Some((540, 960))
    );
    assert_eq!(map_point(rect, rect.max, (1080, 1920)), Some((1079, 1919)));
    assert_eq!(map_point(rect, egui::Pos2::ZERO, (1080, 1920)), None);
}

#[test]
fn proportional_tap_and_group_reset() {
    for (size, expected) in [((720, 1280), (180, 640)), ((1080, 1920), (270, 960))] {
        let Some(Manual::Tap(x, y)) = GroupCommand::Tap(0.25, 0.5).action(size) else {
            panic!()
        };
        assert_eq!((x, y), expected);
    }
    assert!(GroupCommand::Tap(1.1, 0.).action((720, 1280)).is_none());
    let mut wall = Wall {
        broadcast: true,
        active: BTreeMap::from([("a".into(), "1".into())]),
        ..Default::default()
    };
    wall.reconcile(&BTreeMap::from([("a".into(), "2".into())]));
    assert!(!wall.broadcast);
}

#[test]
fn failed_tile_waits_for_explicit_retry_and_transport_change_stops_wall() {
    let mut wall = Wall {
        live: true,
        active: BTreeMap::from([("A".into(), "1".into()), ("B".into(), "2".into())]),
        ..Default::default()
    };
    assert_eq!(wall.queued().as_deref(), Some("A"));
    wall.updated.insert("A".into(), Instant::now());
    wall.failure("A", "VIDEO_FAILED");
    assert!(wall.updated.is_empty());
    assert_eq!(wall.queued().as_deref(), Some("B"));
    wall.failure("B", "FFMPEG_MISSING");
    assert!(wall.queued().is_none());
    wall.images.remove("A");
    assert_eq!(wall.queued().as_deref(), Some("A"));
    wall.reconcile(&BTreeMap::from([
        ("A".into(), "1".into()),
        ("B".into(), "3".into()),
    ]));
    assert!(!wall.live && wall.images.is_empty() && wall.queued().is_none());
}

#[test]
fn tile_geometry_allows_rounding_and_rejects_rotation() {
    assert!(tile_matches((180, 320), (1080, 1920)));
    assert!(tile_matches((148, 320), (1080, 2340)));
    assert!(!tile_matches((180, 320), (1920, 1080)));
    assert!(!tile_matches((180, 320), (1080, 2340)));
    assert!(!tile_matches((0, 0), (0, 0)));
    assert!(!tile_matches((320, 320), (6000, 6000)));
}

#[test]
fn video_failure_disarms_pending_batches() {
    let mut wall = Wall {
        live: true,
        broadcast: true,
        active: BTreeMap::from([("A".into(), "1".into()), ("B".into(), "2".into())]),
        ..Default::default()
    };
    let batch = Arc::downgrade(&wall.alive);
    assert!(!wall.fresh());
    wall.failure("A", "VIDEO_FAILED");
    assert!(!wall.broadcast);
    assert!(batch.upgrade().is_none());
}

#[test]
fn wall_swipe_uses_each_screen_size_and_cancels_invalid_gesture() {
    let rect = egui::Rect::from_min_size(egui::pos2(10., 10.), egui::vec2(100., 200.));
    let sizes = BTreeMap::from([
        ("a".to_owned(), (720, 1280)),
        ("b".to_owned(), (1080, 1920)),
    ]);
    let start = || WallGesture {
        source: "a".into(),
        rect,
        origin: rect.center(),
        at: Instant::now(),
        sizes: sizes.clone(),
    };
    let end = egui::pos2(35., 60.);
    let command = start().finish("a", rect, end, &sizes).unwrap();
    for (size, expected) in [
        ((720, 1280), (360, 640, 180, 320)),
        ((1080, 1920), (540, 960, 270, 480)),
    ] {
        let Some(Manual::Swipe(x, y, u, v, ms)) = command.action(size) else {
            panic!()
        };
        assert_eq!((x, y, u, v), expected);
        assert!((50..=2000).contains(&ms));
    }
    let mut rotated = sizes.clone();
    rotated.insert("b".into(), (1920, 1080));
    assert!(start().finish("a", rect, end, &rotated).is_none());
    assert!(start()
        .finish("a", rect, egui::Pos2::ZERO, &sizes)
        .is_none());
    assert!(start().finish("b", rect, end, &sizes).is_none());
    assert!(start().finish("a", rect.expand(1.), end, &sizes).is_none());
}

#[test]
fn wall_disarm_preserves_capture_but_reconnect_drops_it() {
    let mut wall = Wall {
        active: BTreeMap::from([("A".into(), "1".into()), ("B".into(), "2".into())]),
        broadcast: true,
        text: "draft".into(),
        link: "https://example.org".into(),
        confirm_power: true,
        ..Default::default()
    };
    let capture = Arc::downgrade(&wall.capture_alive);
    let commands = Arc::downgrade(&wall.alive);
    wall.disarm();
    assert!(capture.upgrade().is_some() && commands.upgrade().is_none());
    assert!(!wall.broadcast && !wall.confirm_power);
    assert!(wall.text.is_empty() && wall.link.is_empty());
    wall.broadcast = true;
    wall.text = "another".into();
    wall.reconcile(&BTreeMap::from([
        ("A".into(), "3".into()),
        ("B".into(), "2".into()),
    ]));
    assert!(capture.upgrade().is_none());
    assert!(wall.text.is_empty() && !wall.broadcast);
}

#[test]
fn wall_keyboard_and_payloads_use_manual_validation_for_each_target() {
    let text = GroupCommand::Text("one two".into());
    let link = GroupCommand::Open("https://example.org/?q=a&b=c".into());
    for size in [(1080, 1920), (320, 180)] {
        assert!(matches!(text.action(size),Some(Manual::Text(t)) if t=="one two"));
        assert!(
            matches!(link.action(size),Some(Manual::Open(u)) if u=="https://example.org/?q=a&b=c")
        );
        assert!(matches!(
            GroupCommand::Key(26).action(size),
            Some(Manual::Key(26))
        ));
    }
    for bad in ["", "a\nb", "a%s", "'", "текст", &"a".repeat(513)] {
        assert!(GroupCommand::Text(bad.into()).action((1, 1)).is_none());
    }
    for bad in [
        "file:///etc",
        "https://name:password@example.org",
        "http://a b",
    ] {
        assert!(GroupCommand::Open(bad.into()).action((1, 1)).is_none());
    }
}

#[test]
fn queued_tiles_age_before_display() {
    let now = Instant::now();
    assert!(frame_fresh(now, true));
    assert!(!frame_fresh(now - Duration::from_secs(5), true));
    assert!(frame_fresh(now - Duration::from_secs(6), false));
    assert!(!frame_fresh(now - Duration::from_secs(15), false));
}

#[test]
fn single_viewer_expires_old_input_without_stopping_capture() {
    let mut viewer = Viewer::default();
    viewer.select("A".into(), "1".into());
    viewer.started = true;
    viewer.live = true;
    viewer.taps = true;
    viewer.text = "draft".into();
    viewer.link = "https://example.org".into();
    viewer.package = "com.example.app".into();
    viewer.png = vec![1];
    viewer.pending = Some(8);
    viewer.generation = 8;
    viewer.frame_at = Some(Instant::now() - Duration::from_secs(8));

    viewer.expire_frame();
    assert!(viewer.started && !viewer.taps && viewer.frame_at.is_none());
    assert!(viewer.text.is_empty() && viewer.link.is_empty() && viewer.package.is_empty());
    assert!(viewer.png.is_empty());
    assert_eq!(viewer.pending, Some(viewer.generation));
}

#[test]
fn failed_snapshot_resets_input_before_restart() {
    let (tx, rx) = mpsc::channel();
    let mut viewer = Viewer::default();
    viewer.select("A".into(), "1".into());
    viewer.started = true;
    viewer.taps = true;
    viewer.pending = Some(3);
    viewer.generation = 3;
    viewer.text = "draft".into();
    viewer.reply_rx = Some(rx);

    tx.send(Reply {
        at: Instant::now(),
        token: 3,
        frame: Err("USB_SESSION_CHANGED"),
    })
    .unwrap();
    viewer.poll(&egui::Context::default());
    assert!(!viewer.started && !viewer.taps && viewer.text.is_empty());
    assert_eq!(viewer.error, Some("USB_SESSION_CHANGED"));
}

// The park only exposes the capture half of the wall. It never arms input.
#[derive(Default)]
pub(super) struct Thumbnails(Wall);
impl Thumbnails {
    pub(super) fn controls(&mut self, ui: &mut egui::Ui, targets: &BTreeMap<String, String>) {
        self.0.reconcile(targets);
        if self.0.active.is_empty() {
            if ui
                .add_enabled(
                    (1..=20).contains(&targets.len()),
                    egui::Button::new("Миниатюры"),
                )
                .on_hover_text("Показывать снимки 1–20 выбранных телефонов в текущем фильтре")
                .clicked()
            {
                self.0.begin(targets);
            }
            return;
        }
        self.0.poll_tiles(ui);
        if self.0.replies.is_none() {
            ui.colored_label(Color32::GOLD, "Захват прерван");
        } else {
            ui.ctx().request_repaint_after(POLL_INTERVAL);
        }
        if ui.button("Закрыть миниатюры").clicked() {
            *self = Self::default();
        }
    }

    pub(super) fn tile(&self, ui: &mut egui::Ui, serial: &str, transport: &str) {
        if self.0.active.get(serial).is_none_or(|t| t != transport) {
            return;
        }
        match self.0.images.get(serial) {
            Some(Ok(image))
                if self.0.frames.get(serial).is_some_and(|frame| {
                    frame_fresh(frame.at, false) && frame.session.check().is_ok()
                }) =>
            {
                ui.add(egui::Image::new(image).max_size(egui::vec2(80., 112.)));
            }
            Some(Err(e)) => {
                ui.label("Ошибка").on_hover_text(message(e));
            }
            _ if self.0.replies.is_some() => {
                ui.spinner();
            }
            _ => {}
        }
    }
}

#[test]
fn park_thumbnails_release_pending_frames_on_filter_or_transport_change() {
    let targets = BTreeMap::from([("A".into(), "7".into())]);
    for changed in [
        BTreeMap::new(),
        BTreeMap::from([("A".into(), "8".into())]),
        BTreeMap::from([("B".into(), "7".into())]),
    ] {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut previews = Thumbnails(Wall {
            active: targets.clone(),
            replies: Some(rx),
            ..Default::default()
        });
        let token = Arc::downgrade(&previews.0.capture_alive);
        let render = |state: &mut Thumbnails, selection: &BTreeMap<String, String>| {
            let _ = egui::Context::default().run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| state.controls(ui, selection));
            });
        };
        render(&mut previews, &targets);
        assert!(token.upgrade().is_some());
        tx.send(("A".into(), Instant::now(), Err("USB_SESSION_CHANGED")))
            .unwrap();
        render(&mut previews, &changed);
        assert!(token.upgrade().is_none());
        assert!(previews.0.active.is_empty() && previews.0.images.is_empty());
        assert!(!previews.0.broadcast && previews.0.group_reply.is_none());
        assert!(tx
            .try_send(("A".into(), Instant::now(), Err("old")))
            .is_err());
    }
}

#[test]
fn park_capture_error_clears_all_tiles_and_stops_workers() {
    let (tx, rx) = mpsc::sync_channel(1);
    let mut previews = Thumbnails(Wall {
        active: BTreeMap::from([("A".into(), "7".into()), ("B".into(), "8".into())]),
        images: BTreeMap::from([("B".into(), Err("old"))]),
        replies: Some(rx),
        ..Default::default()
    });
    let token = Arc::downgrade(&previews.0.capture_alive);
    tx.send(("A".into(), Instant::now(), Err("USB_DISCONNECTED")))
        .unwrap();
    let _ = egui::Context::default().run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| previews.0.poll_tiles(ui));
    });
    assert!(previews.0.replies.is_none() && token.upgrade().is_none());
    assert_eq!(previews.0.images.len(), 1);
    assert!(matches!(
        previews.0.images.get("A"),
        Some(Err("USB_DISCONNECTED"))
    ));
}

#[test]
fn disconnected_capture_channel_revokes_input_and_clears_tiles() {
    let (tx, rx) = mpsc::sync_channel(1);
    let mut wall = Wall {
        broadcast: true,
        replies: Some(rx),
        images: BTreeMap::from([("A".into(), Err("old"))]),
        ..Default::default()
    };
    let command = Arc::downgrade(&wall.alive);
    drop(tx);
    let _ = egui::Context::default().run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| wall.poll_tiles(ui));
    });
    assert!(wall.images.is_empty() && wall.replies.is_none());
    assert!(!wall.broadcast && command.upgrade().is_none());
}
impl Viewer {
    pub(super) fn running(&self) -> bool {
        self.started
    }
}
impl Wall {
    pub(super) fn slot_count(&self) -> usize {
        self.frames.len()
    }
}
