#[cfg(test)]
use droidhub_core::hub_client::startup::decode;
use droidhub_core::hub_client::startup::{encode, read, save, store, Pair};
use eframe::egui;
use std::sync::mpsc;
type Result<T> = std::result::Result<T, &'static str>;
const ERROR: &str = "Не удалось обновить настройки автоподключения Hub";
enum Event {
    Read(Pair),
    Saved(bool),
}
#[derive(Default)]
pub struct Startup {
    pending: Option<mpsc::Receiver<Result<Event>>>,
    notice: &'static str,
    enabled: bool,
    initialized: bool,
}
impl Startup {
    fn spawn(&mut self, ctx: &egui::Context, job: impl FnOnce() -> Result<Event> + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        });
    }
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<Pair> {
        if !self.initialized {
            self.initialized = true;
            self.enabled = super::history::storage_dir()
                .join("native-hub.enabled")
                .is_file();
            if self.enabled {
                self.spawn(ctx, || read().map(Event::Read))
            }
        }
        let result = match self.pending.as_ref()?.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(_) => Err(ERROR),
        };
        self.pending = None;
        match result {
            Ok(Event::Read(pair)) => return Some(pair),
            Ok(Event::Saved(on)) => {
                self.enabled = on;
                self.notice = if on {
                    "Автоподключение включено"
                } else {
                    "Автоподключение отключено. Сохранённый токен удалён."
                }
            }
            Err(e) => self.notice = e,
        }
        None
    }
    pub fn controls(
        &mut self,
        ui: &mut egui::Ui,
        address: &str,
        token: &str,
        verified: bool,
    ) -> bool {
        if self.pending.is_some() {
            ui.label("Работа с системным хранилищем…");
            return true;
        }
        if !cfg!(any(windows, target_os = "macos")) {
            return false;
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    verified,
                    egui::Button::new("Сохранить в системе и подключаться при запуске"),
                )
                .clicked()
            {
                match encode(address, token) {
                    Ok(secret) => self.spawn(ui.ctx(), move || {
                        save(&super::history::storage_dir(), Some(&secret), store)
                            .map(|_| Event::Saved(true))
                    }),
                    Err(e) => self.notice = e,
                }
            }
            if self.enabled && ui.button("Забыть сохранённое подключение").clicked()
            {
                self.spawn(ui.ctx(), || {
                    save(&super::history::storage_dir(), None, store).map(|_| Event::Saved(false))
                });
            }
        });
        if !self.notice.is_empty() {
            ui.label(self.notice);
        }
        self.pending.is_some()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoint_and_token_are_one_record() {
        let value = encode("https://example.org/api", "fixture").unwrap();
        let (url, secret) = decode(&value).unwrap();
        assert_eq!(url, "https://example.org/api/devices");
        assert_eq!(*secret, "fixture");
        for bad in [
            "http://localhost/api/devices\nfixture",
            "https://host/api/devices\na\nb",
            "https://host/api/devices\n",
            "bad",
        ] {
            assert!(decode(bad).is_err());
        }
    }
    #[test]
    fn failure_disarms_startup_and_no_secret_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let flag = tmp.path().join("native-hub.enabled");
        save(tmp.path(), Some("secret"), |_| Ok(())).unwrap();
        assert_eq!(std::fs::read(&flag).unwrap(), b"");
        assert!(save(tmp.path(), Some("new"), |_| Err(ERROR)).is_err());
        assert!(!flag.exists());
        save(tmp.path(), None, |s| {
            assert!(s.is_none());
            Ok(())
        })
        .unwrap();
        assert!(!flag.exists());
    }
}
