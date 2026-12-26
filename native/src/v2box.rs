//! V2Box's UI is not a stable API. Only act on a unique, enabled control
//! in a focused V2Box window, never on a system permission dialog.
use super::{package_focused, Device, Manual, Probe, Session};
use crate::{input, network_profile::V2BOX};
use quick_xml::{events::Event, Reader};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const SCREEN: &str = "Не удалось подтвердить состояние V2Box. Проверьте экран телефона.";
const CONSENT: &str = "Подтвердите запрос VPN на телефоне и проверьте сеть.";
const STOP: &str = "Операция остановлена.";
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Screen {
    Connected(Option<(u32, u32)>),
    Consent,
    Disconnected(Option<(u32, u32)>),
    Waiting,
}

fn center(raw: &str) -> Option<(u32, u32)> {
    let (a, b) = raw.strip_prefix('[')?.strip_suffix(']')?.split_once("][")?;
    let point = |s: &str| {
        let (x, y) = s.split_once(',')?;
        Some((x.parse::<u32>().ok()?, y.parse::<u32>().ok()?))
    };
    let ((x, y), (r, b)) = (point(a)?, point(b)?);
    (x < r && y < b && r <= 24000 && b <= 24000).then(|| ((x + r) / 2, (y + b) / 2))
}

fn screen(xml: &[u8]) -> Probe<Screen> {
    let mut reader = Reader::from_reader(xml);
    let mut depth = 0;
    let mut status = None;
    let mut button = None;
    let mut consent = false;
    loop {
        let e = reader.read_event().map_err(|_| SCREEN)?;
        match e {
            Event::Start(ref node) | Event::Empty(ref node) => {
                if depth == 0 {
                    if node.name().as_ref() != b"hierarchy" || matches!(e, Event::Empty(_)) {
                        return Err(SCREEN);
                    }
                } else if node.name().as_ref() != b"node" || depth > 128 {
                    return Err(SCREEN);
                }
                if matches!(e, Event::Start(_)) {
                    depth += 1;
                }
                let (mut pkg, mut id, mut text, mut bounds) =
                    (String::new(), String::new(), String::new(), String::new());
                let mut enabled = true;
                for attr in node.attributes() {
                    let attr = attr.map_err(|_| SCREEN)?;
                    let key = attr.key.as_ref();
                    if !matches!(
                        key,
                        b"package"
                            | b"resource-id"
                            | b"text"
                            | b"bounds"
                            | b"enabled"
                            | b"visible-to-user"
                    ) {
                        continue;
                    }
                    let val = attr
                        .decoded_and_normalized_value(
                            quick_xml::XmlVersion::Implicit1_0,
                            reader.decoder(),
                        )
                        .map_err(|_| SCREEN)?;
                    match key {
                        b"package" => pkg = val.into_owned(),
                        b"resource-id" => id = val.into_owned(),
                        b"text" => text = val.into_owned(),
                        b"bounds" => bounds = val.into_owned(),
                        _ => enabled &= val == "true",
                    }
                }
                if pkg == "com.android.vpndialogs" {
                    consent = true;
                }
                if pkg != V2BOX {
                    continue;
                }
                match id.strip_prefix(V2BOX) {
                    Some(":id/tv_status2") => {
                        if status.replace(text.trim().to_lowercase()).is_some() {
                            return Err(SCREEN);
                        }
                    }
                    Some(":id/buttonConnect2") if enabled => {
                        if button.replace(center(&bounds).ok_or(SCREEN)?).is_some() {
                            return Err(SCREEN);
                        }
                    }
                    _ => {}
                }
            }
            Event::End(_) => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Event::Decl(_) if depth == 0 => (),
            Event::Text(t) if t.as_ref().trim_ascii().is_empty() => (),
            _ => return Err(SCREEN),
        }
    }
    if !xml[reader.buffer_position() as usize..]
        .trim_ascii()
        .is_empty()
    {
        return Err(SCREEN);
    }
    if consent {
        return Ok(Screen::Consent);
    }
    Ok(match (status.as_deref(), button) {
        (Some(s), btn)
            if (s == "connected"
                || s.starts_with("connected,")
                || s.starts_with("connected ")
                || s == "подключено"
                || s.starts_with("подключено,")
                || s.starts_with("подключено ")) =>
        {
            Screen::Connected(btn)
        }
        (Some("disconnected" | "not connected" | "не подключено" | "отключено"), btn) => {
            Screen::Disconnected(btn)
        }
        _ => Screen::Waiting,
    })
}

fn connect(
    mut read: impl FnMut() -> Probe<Screen>,
    mut tap: impl FnMut(u32, u32) -> Probe<()>,
    mut more: impl FnMut() -> bool,
) -> Probe<()> {
    let mut tapped = false;
    loop {
        match read()? {
            Screen::Connected(_) => return Ok(()),
            Screen::Consent => return Err(CONSENT),
            Screen::Disconnected(Some((x, y))) if !tapped => {
                tap(x, y)?;
                tapped = true;
            }
            _ => (),
        }
        if !more() {
            return Err(SCREEN);
        }
    }
}

fn disconnect(
    mut read: impl FnMut() -> Probe<Screen>,
    mut tap: impl FnMut(u32, u32) -> Probe<()>,
    mut more: impl FnMut() -> bool,
) -> Probe<()> {
    let mut tapped = false;
    loop {
        match read()? {
            Screen::Disconnected(_) => return Ok(()),
            Screen::Consent => return Err(CONSENT),
            Screen::Connected(Some((x, y))) if !tapped => {
                tap(x, y)?;
                tapped = true;
            }
            _ => (),
        }
        if !more() {
            return Err(SCREEN);
        }
    }
}

impl Device<'_> {
    pub fn apply_vless(
        &self,
        uri: Zeroizing<String>,
        dir: &Path,
        session: &Session,
        active: impl Fn() -> bool,
    ) -> Probe<()> {
        let lease = input::claim(dir, self.serial)
            .map_err(|_| "Телефон занят или ожидает сверки команды.")?;
        let check = || {
            if !active() {
                return Err(STOP);
            }
            session.check()
        };
        check()?;
        self.manual_claimed(
            Manual::Vless(uri)
                .command()
                .map_err(|_| "Некорректная ссылка VLESS.")?,
            &lease,
            session,
        )
        .map_err(|e| match e {
            "INVALID_VLESS" => "Некорректная ссылка VLESS.",
            _ => "Передача профиля не подтверждена. Проверьте V2Box на телефоне.",
        })?;
        check()?;
        self.manual_claimed(Manual::Launch(V2BOX.into()).command()?, &lease, session)
            .map_err(|_| SCREEN)?;
        let deadline = Instant::now() + Duration::from_secs(12);
        let focused = || {
            check()?;
            let focus = self.execute("exec:dumpsys window displays", false, Some(session))?;
            check()?;
            if !package_focused(&focus, V2BOX) {
                return Err(SCREEN);
            }
            Ok(())
        };
        connect(
            || {
                check()?;
                // ADB exec streams have no controlling TTY. Avoid shared dump paths.
                let mut nonce = [0u8; 16];
                getrandom::fill(&mut nonce).map_err(|_| SCREEN)?;
                let path = format!(
                    "/data/local/tmp/droidhub-ui-{:032x}.xml",
                    u128::from_le_bytes(nonce)
                );
                let command=format!("exec:umask 077; trap 'rm -f {path}' EXIT; uiautomator dump {path} >/dev/null 2>&1 && cat {path}");
                let bytes = Zeroizing::new(self.execute(&command, false, Some(session))?);
                check()?;
                let state = screen(&bytes)?;
                if matches!(state, Screen::Connected(_)) {
                    focused()?;
                }
                Ok(state)
            },
            |x, y| {
                focused()?;
                self.manual_claimed(Manual::Tap(x, y).command()?, &lease, session)
                    .map_err(|_| SCREEN)
            },
            || {
                std::thread::sleep(Duration::from_millis(250));
                Instant::now() < deadline
            },
        )
    }

    pub fn disconnect_v2box(
        &self,
        dir: &Path,
        session: &Session,
        active: impl Fn() -> bool,
    ) -> Probe<()> {
        let lease = input::claim(dir, self.serial)
            .map_err(|_| "Телефон занят или ожидает сверки команды.")?;
        let check = || {
            if !active() {
                return Err(STOP);
            }
            session.check()
        };
        check()?;
        self.manual_claimed(Manual::Launch(V2BOX.into()).command()?, &lease, session)
            .map_err(|_| SCREEN)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let focused = || {
            check()?;
            let focus = self.execute("exec:dumpsys window displays", false, Some(session))?;
            check()?;
            if !package_focused(&focus, V2BOX) {
                return Err(SCREEN);
            }
            Ok(())
        };
        disconnect(
            || {
                check()?;
                let mut nonce = [0u8; 16];
                getrandom::fill(&mut nonce).map_err(|_| SCREEN)?;
                let path = format!(
                    "/data/local/tmp/droidhub-ui-{:032x}.xml",
                    u128::from_le_bytes(nonce)
                );
                let command = format!("exec:umask 077; trap 'rm -f {path}' EXIT; uiautomator dump {path} >/dev/null 2>&1 && cat {path}");
                let bytes = Zeroizing::new(self.execute(&command, false, Some(session))?);
                check()?;
                let state = screen(&bytes)?;
                if matches!(state, Screen::Disconnected(_)) {
                    focused()?;
                }
                Ok(state)
            },
            |x, y| {
                focused()?;
                self.manual_claimed(Manual::Tap(x, y).command()?, &lease, session)
                    .map_err(|_| SCREEN)
            },
            || {
                std::thread::sleep(Duration::from_millis(250));
                Instant::now() < deadline
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn xml(status: &str, extra: &str) -> String {
        format!(
            r#"<hierarchy><node package="{V2BOX}" resource-id="{V2BOX}:id/tv_status2" text="{status}"/><node package="{V2BOX}" resource-id="{V2BOX}:id/buttonConnect2" bounds="[10,30][110,90]"/>{extra}</hierarchy>"#
        )
    }
    #[test]
    fn exact_status_and_control() {
        for s in ["НЕ ПОДКЛЮЧЕНО", "Disconnected", "not connected"] {
            assert_eq!(
                screen(xml(s, "").as_bytes()),
                Ok(Screen::Disconnected(Some((60, 60))))
            );
        }
        for s in [
            "Подключено",
            "Подключено, нажмите для проверки",
            "Connected",
            "Connected, tap to check",
        ] {
            assert_eq!(
                screen(xml(s, "").as_bytes()),
                Ok(Screen::Connected(Some((60, 60))))
            );
        }
        for s in ["Connecting", "reconnected", ""] {
            assert_eq!(screen(xml(s, "").as_bytes()), Ok(Screen::Waiting));
        }
        assert_eq!(
            screen(xml("Disconnected", "").replace(V2BOX, "other").as_bytes()),
            Ok(Screen::Waiting)
        );
        assert_eq!(
            screen(
                xml("Disconnected", "")
                    .replace("[10,30]", "[120,90]")
                    .as_bytes()
            ),
            Err(SCREEN)
        );
        assert_eq!(screen(b"<hierarchy><node/>"), Err(SCREEN));
        assert_eq!(
            screen(xml("Connected", r#"<node package="com.android.vpndialogs"/>"#).as_bytes()),
            Ok(Screen::Consent)
        );
    }
    #[test]
    fn no_repeated_tap_or_permission_click() {
        let mut taps = 0;
        let mut states = [
            Screen::Disconnected(Some((2, 3))),
            Screen::Disconnected(Some((2, 3))),
            Screen::Connected(Some((2, 3))),
        ]
        .into_iter();
        connect(
            || Ok(states.next().unwrap()),
            |_, _| {
                taps += 1;
                Ok(())
            },
            || true,
        )
        .unwrap();
        assert_eq!(taps, 1);
        assert_eq!(
            connect(|| Ok(Screen::Consent), |_, _| panic!(), || false),
            Err(CONSENT)
        );
        assert_eq!(
            connect(|| Ok(Screen::Connected(None)), |_, _| panic!(), || false),
            Ok(())
        );
        assert_eq!(
            connect(|| Ok(Screen::Waiting), |_, _| panic!(), || false),
            Err(SCREEN)
        );

        let mut dtaps = 0;
        let mut dstates = [
            Screen::Connected(Some((5, 6))),
            Screen::Connected(Some((5, 6))),
            Screen::Disconnected(Some((5, 6))),
        ]
        .into_iter();
        disconnect(
            || Ok(dstates.next().unwrap()),
            |_, _| {
                dtaps += 1;
                Ok(())
            },
            || true,
        )
        .unwrap();
        assert_eq!(dtaps, 1);
        assert_eq!(
            disconnect(|| Ok(Screen::Disconnected(None)), |_, _| panic!(), || false),
            Ok(())
        );
    }
}
