//! Read-only preview feeds. No input or frame export is exposed by this view.
use super::*;
use std::collections::BTreeSet;

const LIMIT: usize = 20;
type Target = (String, String);

#[derive(Default)]
pub(crate) struct Candidates {
    inspector: Option<Target>,
    marked: Vec<Target>,
    viewport: Vec<Target>,
}
impl Candidates {
    pub(crate) fn inspect(&mut self, serial: &str, transport: &str) {
        self.inspector = Some((serial.into(), transport.into()));
    }
    pub(crate) fn add(&mut self, serial: &str, transport: &str, marked: bool, visible: bool) {
        let list = if marked {
            &mut self.marked
        } else if visible {
            &mut self.viewport
        } else {
            return;
        };
        // Several script cards can share one live preview and one capture slot.
        if list.len() < LIMIT && !list.iter().any(|(s, t)| s == serial && t == transport) {
            list.push((serial.into(), transport.into()));
        }
    }
    fn targets(self) -> Vec<Target> {
        self.inspector
            .into_iter()
            .chain(self.marked)
            .chain(self.viewport)
            .take(LIMIT)
            .collect()
    }
}

struct Photo {
    target: Target,
    worker: JoinHandle<Result<Frame, &'static str>>,
    requested: Instant,
    expired: bool,
}

#[derive(Default)]
pub(crate) struct Thumbnails {
    wall: Wall,
    photos: Vec<Photo>,
    fallback: BTreeSet<String>,
    external: BTreeSet<String>,
    next_photo: BTreeMap<String, Instant>,
    next_video: Option<Instant>,
}

pub(crate) enum Tile<'a> {
    Frame(&'a egui::TextureHandle, bool),
    Failed(&'static str),
    Pending,
}

impl Tile<'_> {
    pub(crate) fn status(&self) -> &'static str {
        match self {
            Self::Frame(_, true) => "Видео",
            Self::Frame(_, false) => "Снимок",
            Self::Failed(_) | Self::Pending => "Ожидание",
        }
    }

    pub(crate) fn show(self, ui: &mut egui::Ui) {
        match self {
            Self::Frame(texture, _) => {
                ui.add(
                    egui::Image::new(texture)
                        .fit_to_exact_size(ui.available_size())
                        .maintain_aspect_ratio(true)
                        .corner_radius(8.),
                );
            }
            Self::Failed(error) => {
                ui.weak("Нет кадра").on_hover_text(message(error));
            }
            Self::Pending => {
                ui.spinner();
            }
        }
    }
}

impl Thumbnails {
    fn reconcile(&mut self, targets: &[Target]) {
        let active: BTreeMap<_, _> = targets.iter().cloned().collect();
        let same = |s: &String| {
            active
                .get(s)
                .is_some_and(|t| self.wall.active.get(s) == Some(t))
        };
        self.wall.images.retain(|s, _| same(s));
        self.wall.frames.retain(|s, _| same(s));
        self.wall.streams.retain(|s, _| same(s));
        self.wall.updated.retain(|s, _| same(s));
        self.fallback.retain(&same);
        self.external.retain(&same);
        self.next_photo.retain(|s, _| same(s));
        for p in &mut self.photos {
            p.expired |= active.get(&p.target.0) != Some(&p.target.1);
        }
        self.wall.active = active;
    }

    fn accept(
        &mut self,
        ctx: &egui::Context,
        serial: String,
        at: Instant,
        result: Result<Frame, &'static str>,
    ) {
        let mut frame = match result {
            Ok(frame) => frame,
            Err(error) => {
                self.wall.failure(&serial, error);
                self.next_photo
                    .insert(serial, Instant::now() + Duration::from_secs(3));
                return;
            }
        };
        let Some(session) = frame.guard.take() else {
            return;
        };
        if !frame_fresh(at, false) || session.check().is_err() {
            return;
        }
        let size = (frame.width, frame.height);
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [size.0 as usize, size.1 as usize],
            &frame.rgba,
        );
        self.wall
            .frames
            .insert(serial.clone(), TargetFrame { session, size, at });
        self.wall.images.insert(
            serial,
            Ok(ctx.load_texture("park-preview", image, TextureOptions::LINEAR)),
        );
    }

    fn drain(&mut self, ctx: &egui::Context) {
        for i in (0..self.photos.len()).rev() {
            if !self.photos[i].worker.is_finished() {
                continue;
            }
            let photo = self.photos.swap_remove(i);
            let result = photo.worker.join().unwrap_or(Err(STOPPED));
            if !photo.expired && self.wall.active.get(&photo.target.0) == Some(&photo.target.1) {
                self.accept(ctx, photo.target.0, photo.requested, result);
            }
        }
    }

    fn snapshot(&mut self, ctx: &egui::Context, target: Target) {
        let (serial, tid) = target.clone();
        let requested = Instant::now();
        self.next_photo
            .insert(serial.clone(), requested + Duration::from_millis(500));
        let ctx = ctx.clone();
        let worker = thread::spawn(move || {
            let result = (|| {
                let session = Arc::new(Session::open()?);
                let bytes = capture(&serial, &tid, &session)?;
                session.check()?;
                let (w, h) = png_size(&bytes)?;
                if bytes.len() >= 8 * 1024 * 1024 || u64::from(w) * u64::from(h) > 20_000_000 {
                    return Err(TOO_LARGE);
                }
                let mut frame = decode_sized(&bytes, 960)?;
                frame.guard = Some(session);
                Ok(frame)
            })();
            ctx.request_repaint();
            result
        });
        self.photos.push(Photo {
            target,
            worker,
            requested,
            expired: false,
        });
    }

    pub(crate) fn update(
        &mut self,
        ctx: &egui::Context,
        candidates: Candidates,
        external: impl Fn(&str, &str) -> bool,
    ) {
        let targets = candidates.targets();
        self.reconcile(&targets);
        self.drain(ctx);
        if targets.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut snapshots = Vec::new();
        for (s, t) in &targets {
            if external(s, t) {
                self.wall.streams.remove(s);
                self.external.insert(s.clone());
            } else if self.external.remove(s) {
                self.fallback.remove(s);
                self.wall.images.remove(s);
                self.wall.frames.remove(s);
                for photo in &mut self.photos {
                    photo.expired |= photo.target.0 == *s;
                }
            }
            if self.wall.images.get(s).is_some_and(Result::is_err) {
                self.fallback.insert(s.clone());
            }
            if self.fallback.contains(s) || self.external.contains(s) {
                if self.next_photo.get(s).is_none_or(|at| *at <= now)
                    && !self.photos.iter().any(|p| p.target.0 == *s)
                {
                    snapshots.push((s.clone(), t.clone()));
                }
            } else if !self.wall.streams.contains_key(s)
                && self.next_video.is_none_or(|at| at <= now)
            {
                self.wall.streams.insert(
                    s.clone(),
                    super::super::video::Stream::tile(s.clone(), t.clone(), ctx.clone()),
                );
                self.next_video = Some(now + Duration::from_millis(200));
            }
        }
        if !self.wall.streams.is_empty() {
            self.wall.receive_video(ctx, now);
        }
        snapshots.sort_by_key(|(s, _)| self.next_photo.get(s).copied());
        for target in snapshots
            .into_iter()
            .take(1usize.saturating_sub(self.photos.len()))
        {
            self.snapshot(ctx, target);
        }
        ctx.request_repaint_after(POLL_INTERVAL);
    }
    pub(crate) fn aspect(&self, serial: &str, tid: &str) -> Option<f32> {
        match self.tile(serial, tid) {
            Some(Tile::Frame(texture, _)) => {
                let size = texture.size_vec2();
                (size.x > 0. && size.y > 0.).then_some(size.x / size.y)
            }
            _ => None,
        }
    }
    pub(crate) fn tile(&self, serial: &str, tid: &str) -> Option<Tile<'_>> {
        if self.wall.active.get(serial).is_none_or(|t| t != tid) {
            return None;
        }
        let video = self.wall.streams.contains_key(serial);
        match self.wall.images.get(serial) {
            Some(Ok(texture))
                if self
                    .wall
                    .frames
                    .get(serial)
                    .is_some_and(|f| frame_fresh(f.at, video) && f.session.check().is_ok()) =>
            {
                Some(Tile::Frame(texture, video))
            }
            Some(Err(e)) if !self.photos.iter().any(|p| p.target.0 == serial) => {
                Some(Tile::Failed(e))
            }
            _ => Some(Tile::Pending),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_script_cards_share_one_preview_slot_before_the_limit() {
        let mut c = Candidates::default();
        for _ in 0..8 {
            c.add("A", "1", false, true);
        }
        for i in 1..LIMIT {
            c.add(&format!("u{i}"), "2", false, true);
        }
        let targets = c.targets();
        assert_eq!(targets.len(), LIMIT);
        assert_eq!(targets[0], ("A".into(), "1".into()));
        assert_eq!(targets[1].0, "u1");
        assert_eq!(targets.last().unwrap().0, format!("u{}", LIMIT - 1));
    }

    #[test]
    fn inspector_keeps_a_slot_when_more_than_twenty_devices_are_marked() {
        let mut c = Candidates::default();
        for i in 0..25 {
            c.add(&format!("u{i}"), "7", true, true);
        }
        c.inspect("current", "8");
        let targets = c.targets();
        assert_eq!(targets.len(), LIMIT);
        assert_eq!(targets[0], ("current".into(), "8".into()));
    }
    #[test]
    fn marked_first_then_viewport_in_grid_order() {
        let mut c = Candidates::default();
        c.add("hidden", "7", false, false);
        for i in 0..25 {
            c.add(&format!("u{i}"), "1", false, true);
        }
        c.add("Z", "2", true, false);
        c.add("A", "3", true, true);
        let targets = c.targets();
        assert_eq!(targets.len(), 20);
        assert_eq!(targets[0].0, "Z");
        assert_eq!(targets[1].0, "A");
        assert_eq!(targets[19].0, "u17");
    }
    #[test]
    fn late_snapshot_is_rejected_even_after_the_same_phone_returns() {
        let mut previews = Thumbnails::default();
        let a = ("A".to_owned(), "1".to_owned());
        let b = ("B".to_owned(), "2".to_owned());
        previews.reconcile(&[a.clone(), b.clone()]);
        previews.photos.push(Photo {
            target: a.clone(),
            requested: Instant::now(),
            expired: false,
            worker: thread::spawn(|| Err("old")),
        });
        previews.wall.images.insert("B".into(), Err("unchanged"));
        previews.fallback.insert("A".into());
        previews.reconcile(std::slice::from_ref(&b));
        previews.reconcile(&[a, b]);
        assert!(previews.photos[0].expired);
        assert!(!previews.fallback.contains("A"));
        assert!(previews.wall.images.contains_key("B"));
        assert!(!previews.wall.broadcast);
    }
    #[test]
    fn replacement_drops_cached_image_and_capture_error_is_local() {
        let mut p = Thumbnails::default();
        p.reconcile(&[("A".into(), "1".into()), ("B".into(), "2".into())]);
        p.wall.images.insert("B".into(), Err("keep"));
        p.accept(
            &egui::Context::default(),
            "A".into(),
            Instant::now(),
            Err("bad"),
        );
        assert_eq!(p.wall.images.len(), 2);
        p.reconcile(&[("A".into(), "3".into()), ("B".into(), "2".into())]);
        assert!(!p.wall.images.contains_key("A") && !p.next_photo.contains_key("A"));
        assert!(p.wall.images.contains_key("B"));
    }
}
