//! Keep the exact frame selected by the user while the live preview continues.
use super::{egui, save_png, Viewer};
use std::path::PathBuf;
use zeroize::Zeroizing;

pub(super) struct Export {
    png: Zeroizing<Vec<u8>>,
    destination: String,
    #[cfg(target_os = "macos")]
    picker: Option<std::sync::mpsc::Receiver<Result<String, ()>>>,
}

fn destination(raw: &str) -> PathBuf {
    let mut path = PathBuf::from(raw);
    if path.is_absolute() && path.extension().is_none() && !path.is_dir() {
        path.set_extension("png");
    }
    path
}

#[cfg(target_os = "macos")]
fn pick() -> Result<String, ()> {
    // No phone data or user paths enter the script. An empty response is Cancel.
    let script = r#"try
    return POSIX path of (choose file name with prompt "Сохранить кадр в новый файл PNG" default name "frame.png")
on error number -128
    return ""
end try"#;
    let result = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", script])
        .output()
        .map_err(|_| ())?;
    if !result.status.success() {
        return Err(());
    }
    let raw = String::from_utf8(result.stdout).map_err(|_| ())?;
    Ok(raw.strip_suffix('\n').unwrap_or(&raw).to_owned())
}

impl Viewer {
    fn freeze_frame(&self) -> std::io::Result<Export> {
        let png = match &self.pixels {
            Some(video) => video.png()?,
            None => {
                super::png_size(&self.png).map_err(|_| std::io::ErrorKind::InvalidData)?;
                self.png.clone()
            }
        };
        Ok(Export {
            png: Zeroizing::new(png),
            destination: String::new(),
            #[cfg(target_os = "macos")]
            picker: None,
        })
    }

    pub(super) fn save_controls(&mut self, ui: &mut egui::Ui) {
        if self.export.is_none() {
            if !ui
                .add_sized(
                    [ui.available_width(), 30.],
                    egui::Button::new("Сохранить кадр…"),
                )
                .clicked()
            {
                return;
            }
            self.notice.clear();
            let Ok(snapshot) = self.freeze_frame() else {
                self.notice = "Не удалось получить кадр".into();
                return;
            };
            self.export = Some(snapshot);
            #[cfg(target_os = "macos")]
            {
                let (tx, rx) = std::sync::mpsc::channel();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let _ = tx.send(pick());
                    ctx.request_repaint();
                });
                self.export.as_mut().unwrap().picker = Some(rx);
            }
        }
        let Some(export) = self.export.as_mut() else {
            return;
        };
        #[allow(unused_mut)]
        let mut save = false;
        #[cfg(target_os = "macos")]
        if let Some(rx) = &export.picker {
            match rx.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ui.weak("Кадр зафиксирован. Выберите файл…");
                    return;
                }
                Ok(Ok(path)) if path.is_empty() => {
                    self.export = None;
                    return;
                }
                Ok(Ok(path)) => {
                    export.destination = path;
                    save = true;
                }
                _ => self.notice = "Укажите путь к новому PNG вручную.".into(),
            }
            export.picker = None;
        }
        ui.weak("Кадр зафиксирован");
        let input = ui.add(
            egui::TextEdit::singleline(&mut export.destination)
                .desired_width(ui.available_width())
                .hint_text("Полный путь к новому PNG"),
        );
        if ui.button("Отмена").clicked() {
            self.export = None;
            self.notice.clear();
            return;
        }
        if ui.button("Сохранить").clicked()
            || save
            || (input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
        {
            match save_png(&destination(&export.destination), &export.png) {
                Ok(()) => {
                    self.export = None;
                    self.notice = "Кадр сохранён".into();
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    self.notice = "Файл уже существует. Выберите другое имя.".into()
                }
                Err(_) => self.notice = "Проверьте полный путь и расширение .png".into(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::Pixels;

    #[test]
    fn frozen_video_survives_next_frame_but_not_transport_change() {
        let mut v = Viewer::default();
        v.select("A".into(), "7".into());
        v.pixels = Some(Pixels {
            width: 1,
            height: 1,
            rgb: vec![1, 2, 3],
        });
        v.export = Some(v.freeze_frame().unwrap());
        v.pixels.as_mut().unwrap().rgb.fill(42);
        let frozen = image::load_from_memory(&v.export.as_ref().unwrap().png).unwrap();
        assert_eq!(frozen.to_rgb8().as_raw(), &[1, 2, 3]);
        v.select("A".into(), "8".into());
        assert!(v.export.is_none());
    }
    #[test]
    fn captures_original_png_and_appends_extension_only_if_missing() {
        let mut v = Viewer::default();
        assert!(v.freeze_frame().is_err());
        let dir = tempfile::tempdir().unwrap();
        let name = dir.path().join("Мой кадр");
        let p = destination(name.to_str().unwrap());
        assert_eq!(p, name.with_extension("png"));
        let wrong = name.with_extension("jpg");
        assert_eq!(destination(wrong.to_str().unwrap()), wrong);
        let original = Pixels {
            width: 1,
            height: 1,
            rgb: vec![1, 2, 3],
        }
        .png()
        .unwrap();
        v.png = original.clone();
        let export = v.freeze_frame().unwrap();
        v.png.clear();
        save_png(&p, &export.png).unwrap();
        assert_eq!(std::fs::read(p).unwrap(), original);
    }
}
