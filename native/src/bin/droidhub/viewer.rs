//! Живой предпросмотр экрана выбранного USB-устройства.
//!
//! Инспектор открывает видео и при сбое декодера переключается на снимки.
//! При смене устройства или транспорта отбрасываем прежний кадр и жесты.

use droidhub_core::usb::inspector::{Control, Input, MAX_PASTE};
use droidhub_core::usb::{Device, Manual, Session};
use eframe::egui::{self, RichText, TextureOptions};
#[path = "frame_export.rs"]
mod frame_export;
struct CommandReply {
    generation: u64,
    success: bool,
    text: String,
    copy: Option<zeroize::Zeroizing<String>>,
}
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
    export: Option<frame_export::Export>,
    text: String,
    link: String,
    package: String,
    taps: bool,
    default_taps: bool,
    canvas_focus: Option<egui::Id>,
    keyboard: Keyboard,
    pending_scroll: egui::Vec2,
    drag: Option<Gesture>,
    notice: String,
    action: Option<Receiver<CommandReply>>,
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
    pub(super) fn opened() -> Self {
        let mut viewer = Self::default();
        viewer.live = true;
        viewer.taps = true;
        viewer.default_taps = true;
        viewer.start();
        viewer
    }
    fn update_frame(&mut self, ui: &mut egui::Ui, selected: &BTreeMap<String, String>) {
        self.reconcile(selected);
        self.expire_frame();
        if self.started && self.live {
            self.live_frame(ui.ctx())
        } else {
            self.poll(ui.ctx());
        }
        self.expire_frame();
    }
    pub fn show(&mut self, ui: &mut egui::Ui, selected: &BTreeMap<String, String>) {
        self.update_frame(ui, selected);
        self.controls(ui, selected);
        self.inspector(ui);
        self.schedule();
        self.preview(ui, selected, true);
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
            self.export = None;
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
        if self.live
            && self.control().is_some()
            && self.guard.as_ref().is_some_and(|g| g.check().is_ok())
        {
            return;
        }
        if self.frame_at.is_some_and(|at| !frame_fresh(at, self.live)) {
            self.clear_frame();
        }
    }

    fn release_input(&mut self) {
        self.canvas_focus = None;
        self.keyboard.clear();
        self.pending_scroll = egui::Vec2::ZERO;
        self.drag = None;
    }

    fn clear_frame(&mut self) {
        self.export = None;
        self.frame_at = None;
        self.pixels = None;
        self.sample = None;
        self.fps = 0;
        self.frame_count = 0;
        self.text.clear();
        self.link.clear();
        self.package.clear();
        self.taps = self.default_taps;
        self.release_input();
        self.texture = None;
        self.png.clear();
        self.guard = None;
        self.notice.clear();
    }

    fn start(&mut self) {
        self.release_input();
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

    fn control(&self) -> Option<Arc<Control>> {
        self.stream.as_ref()?.control()
    }
    fn accepts(&self, text: &str) -> bool {
        if self.control().is_some() {
            !text.is_empty() && text.len() <= MAX_PASTE
        } else {
            droidhub_core::usb::valid_text(text)
        }
    }
    fn send_control(&mut self, input: Input) {
        if self.action.is_some() {
            return;
        }
        let (Some(c), Some(guard)) = (self.control(), self.guard.clone()) else {
            return;
        };
        let generation = self.generation;
        let (tx, rx) = mpsc::channel();
        self.action = Some(rx);
        let repaint = self.stream.as_ref().map(|s| s.repaint_context());
        std::thread::spawn(move || {
            let result = c.send(
                input,
                &super::history::storage_dir().join("device-input"),
                &guard,
            );
            let success = result.is_ok();
            let (notice, copy) = match result {
                Ok(copy) => (String::new(), copy),
                Err("INPUT_OUTCOME_UNKNOWN") => (
                    "Проверьте результат на телефоне и журнал ввода.".into(),
                    None,
                ),
                Err(_) => ("Не удалось передать команду scrcpy.".into(), None),
            };
            let _ = tx.send(CommandReply {
                generation,
                success,
                text: notice,
                copy,
            });
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
    }
    fn send(&mut self, command: Manual) {
        if self.control().is_some() {
            if let Manual::Text(text) = command {
                self.send_control(Input::Paste(text));
                return;
            }
        }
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
        let repaint = self.stream.as_ref().map(|s| s.repaint_context());
        thread::spawn(move || {
            let outcome = Device::new(&serial, &tid).manual(
                command,
                &super::history::storage_dir().join("device-input"),
                &guard,
            );
            let success = outcome.is_ok();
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
            let _ = tx.send(CommandReply {
                generation,
                success,
                text,
                copy: None,
            });
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        });
    }
    fn poll_command(&mut self, ui: &mut egui::Ui) {
        if let Some(rx) = &self.action {
            match rx.try_recv() {
                Ok(CommandReply {
                    generation,
                    success,
                    text,
                    copy,
                }) => {
                    if generation == self.generation {
                        if let Some(value) = copy {
                            if self
                                .canvas_focus
                                .is_some_and(|id| ui.memory(|m| m.has_focus(id)))
                                && self.taps
                                && ui.input(|i| i.focused && !i.pointer.any_pressed())
                                && !egui::Popup::is_any_open(ui.ctx())
                                && ui.memory(|m| m.top_modal_layer().is_none())
                                && self.guard.as_ref().is_some_and(|g| g.check().is_ok())
                                && self.texture.is_some()
                            {
                                ui.ctx().copy_text(value.to_string());
                            }
                        }
                        if !success {
                            self.keyboard.clear();
                            self.pending_scroll = egui::Vec2::ZERO;
                        }
                        self.notice = text
                    }
                    self.action = None
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.action = None;
                    self.keyboard.clear();
                    self.pending_scroll = egui::Vec2::ZERO;
                    self.notice = "Команда прервана".into()
                }
                Err(_) => ui.ctx().request_repaint_after(POLL_INTERVAL),
            }
        }
    }
    fn inspector(&mut self, ui: &mut egui::Ui) {
        self.poll_command(ui);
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
            let label = if self.control().is_some() {
                "Передавать нажатия, свайпы и ввод с клавиатуры на выбранный телефон"
            } else {
                "Передавать нажатия и свайпы по кадру на выбранный телефон"
            };
            ui.checkbox(&mut self.taps, label);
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
            self.save_controls(ui);
        }
        if !self.notice.is_empty() {
            ui.label(&self.notice);
        }
    }

    fn preview(&mut self, ui: &mut egui::Ui, selected: &BTreeMap<String, String>, active: bool) {
        ui.separator();
        if let Some(code) = self.error {
            ui.colored_label(crate::chrome::colors().error, message(code));
        }
        if selected.is_empty() {
            self.release_input();
            ui.weak("Устройство не выбрано.");
            return;
        }
        let Some(texture) = self.texture.as_ref() else {
            self.release_input();
            if self.started {
                ui.weak("Ожидание кадра…");
            } else {
                ui.weak("Предпросмотр остановлен.");
            }
            return;
        };
        let Some(rect) = preview_rect(ui.available_rect_before_wrap(), texture.size_vec2()) else {
            self.release_input();
            return;
        };
        let response = ui.put(
            rect,
            egui::Image::new(egui::load::SizedTexture::from_handle(texture))
                .fit_to_exact_size(rect.size())
                .sense(if self.taps {
                    egui::Sense::click_and_drag()
                } else {
                    egui::Sense::hover()
                }),
        );
        let available = self.taps
            && ui.input(|i| i.focused)
            && !egui::Popup::is_any_open(ui.ctx())
            && ui.memory(|m| m.top_modal_layer().is_none())
            && self.guard.as_ref().is_some_and(|g| g.check().is_ok());
        if !available || !active || !response.has_focus() || self.canvas_focus != Some(response.id)
        {
            self.canvas_focus = None;
            self.keyboard.clear();
        }
        if !available {
            self.release_input();
            return;
        }
        if active && response.clicked_by(egui::PointerButton::Primary) {
            response.request_focus();
            self.canvas_focus = Some(response.id);
        }
        let focused = self.canvas_focus == Some(response.id);
        let keys = focused
            && !response.gained_focus()
            && !response.dragged()
            && !ui.input(|i| {
                i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released()
            })
            && self.drag.is_none();
        if focused && self.control().is_some() {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    response.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: false,
                    },
                )
            });
            if keys {
                if !ui.input_mut(|i| self.keyboard.collect(&mut i.events)) {
                    self.notice = "Ввод прерван. Проверьте текст на телефоне.".into();
                    return;
                }
                if self.action.is_none() {
                    if let Some(input) = self.keyboard.0.pop_front() {
                        self.send_control(input);
                        return;
                    }
                }
            } else {
                self.keyboard.clear();
            }
        } else {
            self.keyboard.clear();
        }
        if response.hovered()
            && self.control().is_some()
            && !response.dragged()
            && self.drag.is_none()
        {
            if let Some((x, y)) = ui.input_mut(|i| scroll_delta(&mut i.events)) {
                self.pending_scroll += egui::vec2(x, y);
            }
        } else {
            self.pending_scroll = egui::Vec2::ZERO;
        }
        if self.action.is_some() {
            self.drag = None;
            return;
        }
        if response.secondary_clicked() {
            self.drag = None;
            self.send(Manual::Key(4));
            return;
        }
        if keys && self.control().is_none() {
            if let Some(event) = ui.input_mut(|i| take_paste(&mut i.events)) {
                match event {
                    Ok(text) => self.send(Manual::Text(text)),
                    Err(()) => self.notice = "Вставка недоступна. Допустимо до 512 печатных ASCII-символов без апострофа и %s.".into(),
                }
                return;
            }
        }
        let Ok(size) = self
            .pixels
            .as_ref()
            .map_or_else(|| png_size(&self.png), |p| Ok((p.width, p.height)))
        else {
            return;
        };
        if response.hovered()
            && self.control().is_some()
            && !response.dragged()
            && self.drag.is_none()
        {
            if let Some(point) = response
                .hover_pos()
                .and_then(|p| map_point(response.rect, p, size))
            {
                if self.pending_scroll != egui::Vec2::ZERO {
                    let d = std::mem::take(&mut self.pending_scroll);
                    self.send_control(Input::Scroll {
                        point,
                        size,
                        delta: (d.x, d.y),
                    });
                    return;
                }
            }
        }
        if response.drag_started_by(egui::PointerButton::Primary) {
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
        let dragging_end = response.drag_stopped() && self.drag.is_some();
        let end = response
            .interact_pointer_pos()
            .or_else(|| {
                dragging_end
                    .then(|| ui.input(|i| i.pointer.latest_pos()))
                    .flatten()
            })
            .and_then(|p| gesture_endpoint(response.rect, p, size, dragging_end));
        if response.drag_stopped_by(egui::PointerButton::Primary) {
            if let (Some(d), Some((x, y))) = (self.drag.take(), end) {
                if d.rect == response.rect && d.size == size && d.guard.check().is_ok() {
                    self.send(drag_action(d.start, (x, y), d.at.elapsed()));
                }
            }
        } else if response.clicked_by(egui::PointerButton::Primary) {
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

pub(super) fn message(code: &'static str) -> &'static str {
    match code {
        "INSPECTOR_SERVER_INVALID" => {
            "Сервер scrcpy изменился или недоступен. Проверьте его в настройках."
        }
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
        self.receive_video(ctx, now);
    }

    fn receive_video(&mut self, ctx: &egui::Context, now: Instant) {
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
                crate::chrome::colors().error,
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
                                        crate::chrome::colors().warning,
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

fn edit_code(key: egui::Key) -> Option<u8> {
    use egui::Key::*;
    Some(match key {
        Backspace => 67,
        Delete => 112,
        Enter => 66,
        Tab => 61,
        ArrowLeft => 21,
        ArrowRight => 22,
        ArrowUp => 19,
        ArrowDown => 20,
        Home => 122,
        End => 123,
        PageUp => 92,
        PageDown => 93,
        _ => return None,
    })
}

fn canvas_shortcut(events: &mut Vec<egui::Event>) -> Option<Input> {
    let i = events.iter().position(|event| match event {
        egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_) => true,
        egui::Event::Text(text) => !text.is_empty() && !text.chars().any(char::is_control),
        egui::Event::Key {
            key,
            modifiers,
            pressed: true,
            repeat,
            ..
        } => {
            if modifiers.command || modifiers.ctrl || modifiers.mac_cmd {
                *key == egui::Key::A && !repeat && !modifiers.alt && !modifiers.shift
            } else {
                !modifiers.alt && edit_code(*key).is_some()
            }
        }
        _ => false,
    })?;
    Some(match events.remove(i) {
        egui::Event::Copy => Input::Copy { cut: false },
        egui::Event::Cut => Input::Copy { cut: true },
        egui::Event::Paste(text) => Input::Paste(text),
        egui::Event::Text(text) => Input::Typed(zeroize::Zeroizing::new(text)),
        egui::Event::Key {
            key: egui::Key::A, ..
        } => Input::SelectAll,
        egui::Event::Key { key, modifiers, .. } => Input::Edit {
            code: edit_code(key)?,
            shift: modifiers.shift,
        },
        _ => unreachable!(),
    })
}

// Serialize quick keystrokes while the previous USB command is journalled.
#[derive(Default)]
struct Keyboard(std::collections::VecDeque<Input>);
impl Keyboard {
    fn clear(&mut self) {
        use zeroize::Zeroize;
        for action in self.0.drain(..) {
            if let Input::Paste(mut text) = action {
                text.zeroize();
            }
        }
    }
    fn collect(&mut self, events: &mut Vec<egui::Event>) -> bool {
        const LIMIT: usize = 32;
        use droidhub_core::usb::inspector::MAX_TYPED;
        while let Some(action) = canvas_shortcut(events) {
            if let Input::Typed(text) = &action {
                if let Some(Input::Typed(last)) = self.0.back_mut() {
                    if last.len() + text.len() <= MAX_TYPED {
                        last.push_str(text);
                        continue;
                    }
                }
            }
            let invalid = match &action {
                Input::Typed(s) => s.len() > MAX_TYPED,
                Input::Paste(s) => s.is_empty() || s.len() > MAX_PASTE,
                _ => false,
            };
            self.0.push_back(action);
            if invalid || self.0.len() > LIMIT {
                self.clear();
                return false;
            }
        }
        true
    }
}
impl Drop for Keyboard {
    fn drop(&mut self) {
        self.clear();
    }
}

fn scroll_delta(events: &mut Vec<egui::Event>) -> Option<(f32, f32)> {
    let mut sum = egui::Vec2::ZERO;
    events.retain(|e| {
        let egui::Event::MouseWheel {
            unit,
            delta,
            modifiers,
        } = e
        else {
            return true;
        };
        if modifiers.command || modifiers.ctrl || modifiers.alt || !delta.is_finite() {
            return true;
        }
        let mut d = *delta;
        if modifiers.shift && d.x == 0. {
            d = egui::vec2(d.y, 0.);
        }
        sum += match unit {
            egui::MouseWheelUnit::Point => egui::vec2(-d.x / 40., d.y / 80.),
            egui::MouseWheelUnit::Line => egui::vec2(-d.x, d.y) * 0.8,
            egui::MouseWheelUnit::Page => egui::vec2(-d.x, d.y),
        };
        false
    });
    (sum != egui::Vec2::ZERO).then_some((sum.x, sum.y))
}

fn take_paste(events: &mut Vec<egui::Event>) -> Option<Result<String, ()>> {
    let index = events
        .iter()
        .position(|e| matches!(e, egui::Event::Paste(_)))?;
    let egui::Event::Paste(text) = events.remove(index) else {
        unreachable!()
    };
    Some(if droidhub_core::usb::valid_text(&text) {
        Ok(text)
    } else {
        Err(())
    })
}

fn drag_action(start: (u32, u32), end: (u32, u32), elapsed: Duration) -> Manual {
    if start.0.abs_diff(end.0) <= 8
        && start.1.abs_diff(end.1) <= 8
        && elapsed < Duration::from_millis(300)
    {
        Manual::Tap(end.0, end.1)
    } else {
        Manual::Swipe(
            start.0,
            start.1,
            end.0,
            end.1,
            elapsed.as_millis().clamp(50, 2000) as u32,
        )
    }
}

fn gesture_endpoint(
    rect: egui::Rect,
    pos: egui::Pos2,
    size: (u32, u32),
    dragging: bool,
) -> Option<(u32, u32)> {
    if !rect.is_positive() || !pos.is_finite() {
        return None;
    }
    map_point(rect, if dragging { rect.clamp(pos) } else { pos }, size)
}

#[test]
fn canvas_paste_preserves_other_events_and_rejects_unsupported_text_whole() {
    let mut events = vec![
        egui::Event::Copy,
        egui::Event::Paste("one two".into()),
        egui::Event::Cut,
    ];
    assert_eq!(take_paste(&mut events), Some(Ok("one two".into())));
    assert!(matches!(
        events.as_slice(),
        [egui::Event::Copy, egui::Event::Cut]
    ));
    assert!(take_paste(&mut events).is_none());
    for text in ["", "hello\nworld", "Привет", "a%s", "a'b"] {
        assert_eq!(
            take_paste(&mut vec![egui::Event::Paste(text.into())]),
            Some(Err(()))
        );
    }
}

#[test]
fn only_a_swipe_started_on_canvas_can_end_outside_the_frame() {
    let rect = egui::Rect::from_min_size(egui::pos2(10., 20.), egui::vec2(100., 200.));
    for (point, expected) in [
        (egui::pos2(-5., 120.), (0, 1000)),
        (egui::pos2(160., 300.), (999, 1999)),
        (egui::pos2(60., 0.), (500, 0)),
    ] {
        assert_eq!(
            gesture_endpoint(rect, point, (1000, 2000), true),
            Some(expected)
        );
        assert_eq!(gesture_endpoint(rect, point, (1000, 2000), false), None);
    }
}

fn preview_rect(area: egui::Rect, size: egui::Vec2) -> Option<egui::Rect> {
    if !area.is_positive() || !area.is_finite() || size.x <= 0. || size.y <= 0. {
        return None;
    }
    let scale = (area.width() / size.x).min(area.height() / size.y);
    Some(egui::Rect::from_center_size(area.center(), size * scale))
}

#[test]
fn preview_centers_both_orientations_and_ignores_letterbox_input() {
    let area = egui::Rect::from_min_size(egui::pos2(22., 18.), egui::vec2(600., 400.));
    for (size, expected, outside) in [
        (
            egui::vec2(180., 360.),
            egui::vec2(200., 400.),
            area.left_center(),
        ),
        (
            egui::vec2(1920., 960.),
            egui::vec2(600., 300.),
            area.center_top(),
        ),
    ] {
        let rect = preview_rect(area, size).unwrap();
        assert_eq!(rect.center(), area.center());
        assert!((rect.size() - expected).length() < 0.001);
        assert_eq!(map_point(rect, outside, (1080, 1920)), None);
        assert_eq!(
            map_point(rect, area.center(), (1080, 1920)),
            Some((540, 960))
        );
    }
    assert!(preview_rect(egui::Rect::NOTHING, egui::vec2(100., 100.)).is_none());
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

#[test]
fn opened_viewer_enables_taps_and_survives_initial_selection() {
    let mut viewer = Viewer::opened();
    assert!(viewer.taps && viewer.default_taps);
    viewer.reconcile(&BTreeMap::from([("A".into(), "1".into())]));
    assert!(viewer.taps);
    viewer.taps = false;
    viewer.default_taps = false;
    viewer.clear_frame();
    assert!(!viewer.taps);
}

#[test]
fn tiny_trackpad_drag_registers_as_tap_and_real_drag_as_swipe() {
    assert!(matches!(
        drag_action((500, 900), (504, 903), Duration::from_millis(80)),
        Manual::Tap(504, 903)
    ));
    assert!(matches!(
        drag_action((500, 900), (500, 400), Duration::from_millis(120)),
        Manual::Swipe(500, 900, 500, 400, 120)
    ));
}

#[path = "park_previews.rs"]
mod park_previews;
pub(super) use park_previews::{Candidates, Thumbnails, Tile};

#[test]
fn wall_snapshots_release_pending_frames_on_filter_or_transport_change() {
    let targets = BTreeMap::from([("A".into(), "7".into())]);
    for changed in [
        BTreeMap::new(),
        BTreeMap::from([("A".into(), "8".into())]),
        BTreeMap::from([("B".into(), "7".into())]),
    ] {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut previews = Wall {
            active: targets.clone(),
            replies: Some(rx),
            ..Default::default()
        };
        let token = Arc::downgrade(&previews.capture_alive);
        previews.reconcile(&targets);
        assert!(token.upgrade().is_some());
        tx.send(("A".into(), Instant::now(), Err("USB_SESSION_CHANGED")))
            .unwrap();
        previews.reconcile(&changed);
        assert!(token.upgrade().is_none());
        assert!(previews.active.is_empty() && previews.images.is_empty());
        assert!(!previews.broadcast && previews.group_reply.is_none());
        assert!(tx
            .try_send(("A".into(), Instant::now(), Err("old")))
            .is_err());
    }
}

#[test]
fn wall_capture_error_clears_all_tiles_and_stops_workers() {
    let (tx, rx) = mpsc::sync_channel(1);
    let mut previews = Wall {
        active: BTreeMap::from([("A".into(), "7".into()), ("B".into(), "8".into())]),
        images: BTreeMap::from([("B".into(), Err("old"))]),
        replies: Some(rx),
        ..Default::default()
    };
    let token = Arc::downgrade(&previews.capture_alive);
    tx.send(("A".into(), Instant::now(), Err("USB_DISCONNECTED")))
        .unwrap();
    let _ = egui::Context::default().run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| previews.poll_tiles(ui));
    });
    assert!(previews.replies.is_none() && token.upgrade().is_none());
    assert_eq!(previews.images.len(), 1);
    assert!(matches!(
        previews.images.get("A"),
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

#[path = "inspector.rs"]
mod inspector;
pub(super) use inspector::Inspector;

#[test]
fn trackpad_preserves_axes_and_leaves_zoom_to_the_app() {
    let wheel = |x, y, modifiers| egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(x, y),
        modifiers,
    };
    let mut events = vec![
        wheel(-10., 0., egui::Modifiers::NONE),
        wheel(0., 20., egui::Modifiers::NONE),
        wheel(0., 50., egui::Modifiers::COMMAND),
    ];
    assert_eq!(scroll_delta(&mut events), Some((0.25, 0.25)));
    assert_eq!(events.len(), 1);
    assert!(scroll_delta(&mut events).is_none());
}
#[test]
fn scrcpy_shortcuts_route_unicode_and_consume_only_one_action() {
    let mut events = vec![
        egui::Event::Paste("Тест 👋".into()),
        egui::Event::Copy,
        egui::Event::Cut,
    ];
    assert!(matches!(canvas_shortcut(&mut events),Some(Input::Paste(s)) if s=="Тест 👋"));
    assert!(matches!(
        canvas_shortcut(&mut events),
        Some(Input::Copy { cut: false })
    ));
    assert!(matches!(
        canvas_shortcut(&mut events),
        Some(Input::Copy { cut: true })
    ));
    assert!(events.is_empty());
}

#[cfg(test)]
mod canvas_keyboard_tests {
    use super::*;
    use egui::{Event, Key, Modifiers};
    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn typed_text_is_ordered_with_shortcuts_and_shift_navigation() {
        let mut events = vec![
            Event::Text("A".into()),
            Event::Text("б".into()),
            key(Key::ArrowLeft, Modifiers::SHIFT),
            Event::Copy,
            key(Key::Backspace, Modifiers::NONE),
            Event::Paste("🙂".into()),
        ];
        let mut queue = Keyboard::default();
        assert!(queue.collect(&mut events));
        assert!(events.is_empty());
        assert!(matches!(queue.0.pop_front(),Some(Input::Typed(text)) if *text=="Aб"));
        assert!(matches!(
            queue.0.pop_front(),
            Some(Input::Edit {
                code: 21,
                shift: true
            })
        ));
        assert!(matches!(
            queue.0.pop_front(),
            Some(Input::Copy { cut: false })
        ));
        assert!(matches!(
            queue.0.pop_front(),
            Some(Input::Edit {
                code: 67,
                shift: false
            })
        ));
        assert!(matches!(queue.0.pop_front(),Some(Input::Paste(text)) if text=="🙂"));
        assert!(queue.0.is_empty());
    }

    #[test]
    fn edit_mapping_preserves_local_shortcuts() {
        use Key::*;
        for (k, code) in [
            (Backspace, 67),
            (Delete, 112),
            (Enter, 66),
            (Tab, 61),
            (ArrowLeft, 21),
            (ArrowRight, 22),
            (ArrowUp, 19),
            (ArrowDown, 20),
            (Home, 122),
            (End, 123),
            (PageUp, 92),
            (PageDown, 93),
        ] {
            assert_eq!(edit_code(k), Some(code));
            let mut local = vec![
                key(k, Modifiers::CTRL),
                key(k, Modifiers::ALT),
                key(Escape, Modifiers::NONE),
            ];
            assert!(canvas_shortcut(&mut local).is_none());
            assert_eq!(local.len(), 3);
        }
    }

    #[test]
    fn queued_keyboard_is_discarded_on_reconnect_and_command_failure() {
        let mut v = Viewer::default();
        v.select("A".into(), "1".into());
        v.canvas_focus = Some(egui::Id::new("canvas"));
        v.pending_scroll = egui::vec2(1., 2.);
        assert!(v.keyboard.collect(&mut vec![Event::Text("first".into())]));
        v.select("A".into(), "2".into());
        assert!(v.keyboard.0.is_empty() && v.canvas_focus.is_none());
        assert_eq!(v.pending_scroll, egui::Vec2::ZERO);
        assert!(v.keyboard.collect(&mut vec![Event::Text("second".into())]));
        let (tx, rx) = mpsc::channel();
        v.action = Some(rx);
        tx.send(CommandReply {
            generation: v.generation,
            success: false,
            text: String::new(),
            copy: None,
        })
        .unwrap();
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| v.poll_command(ui));
        });
        assert!(v.keyboard.0.is_empty() && v.action.is_none());
    }

    #[test]
    fn queue_rejects_overflow_and_drops_partial_input() {
        let mut keyboard = Keyboard::default();
        assert!(!keyboard.collect(&mut vec![key(Key::Enter, Modifiers::NONE); 33]));
        assert!(keyboard.0.is_empty());
        assert!(!keyboard.collect(&mut vec![Event::Copy, Event::Text("x".repeat(301))]));
        assert!(keyboard.0.is_empty());
    }
}
