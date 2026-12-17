use super::route::{Level, Report};
use droidhub_core::{
    hub_client, input, network_profile, proxy,
    usb::{checked_url, Session},
};
use rusqlite::{Connection, OpenFlags};
use std::{path::Path, thread, time::Duration};
use zeroize::Zeroizing;

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation {
    Local,
    Online,
    Apply,
    Rotate,
}

impl Operation {
    pub fn changes_state(self) -> bool {
        matches!(self, Self::Apply | Self::Rotate)
    }
}

fn rotation_url(path: &Path, serial: &str) -> Result<Zeroizing<String>> {
    const MISSING: &str = "Для телефона не задан URL ротации IP.";
    let db =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|_| MISSING)?;
    let raw = Zeroizing::new(db.query_row(
        "SELECT rotation_url FROM phone_bindings WHERE serial=? AND length(rotation_url) BETWEEN 1 AND 2048",
        [serial], |r| r.get::<_, String>(0)
    ).map_err(|_| MISSING)?);
    let url = checked_url(&raw).map_err(|_| "Проверьте URL ротации HTTP или HTTPS.")?;
    if url.host_str().is_none() || url.fragment().is_some() {
        return Err("Проверьте адрес сервера ротации.");
    }
    Ok(raw)
}

fn rotate(
    mut observe: impl FnMut() -> Result<Report>,
    request: impl FnOnce() -> Result<()>,
    pause: impl Fn(),
) -> Result<Report> {
    let before = observe()?
        .confirmed_ip
        .ok_or("До ротации внешний IP с телефона не подтверждён.")?;
    request()?;
    for attempt in 0..3 {
        if attempt > 0 {
            pause();
        }
        let mut report = observe()?;
        if report.confirmed_ip.is_some_and(|after| after != before) {
            report.add(
                "Ротация IP",
                Level::Ok,
                "Телефон подтвердил смену выходного IP.",
            );
            return Ok(report);
        }
    }
    Err("Сервер принял запрос, но смена выходного IP телефона не подтверждена.")
}

pub(super) fn run(
    operation: Operation,
    serial: &str,
    transport: &str,
    session: &Session,
    active: impl Fn() -> bool,
    inspect: impl Fn() -> Result<Report>,
) -> Result<Report> {
    let check = || {
        if !active() {
            return Err("Проверка остановлена");
        }
        session.check()
    };
    check()?;
    match operation {
        Operation::Local | Operation::Online => inspect(),
        Operation::Apply => {
            let dir = super::history::storage_dir();
            let path = dir.join("network-module.sqlite3");
            if network_profile::load(&path, serial)?.mode == "vless_cascade" {
                let profile = network_profile::load(&path, serial)?;
                let uri = vless_uri(&path, serial)?;
                check()?;
                droidhub_core::usb::Device::new(serial, transport).apply_vless(
                    uri,
                    &dir.join("device-input"),
                    session,
                    || active() && network_profile::load(&path, serial).is_ok_and(|p| p == profile),
                )?;
                let mut report = inspect().unwrap_or_else(Report::failure);
                report.add(
                    "V2Box",
                    Level::Ok,
                    "Профиль передан. V2Box показывает подключение.",
                );
                return Ok(report);
            }
            let plan = proxy::prepare(serial, transport, proxy::Action::Apply)?;
            check()?;
            let result = plan.execute()?;
            let mut report = inspect().unwrap_or_else(Report::failure);
            report.add("Применение профиля", Level::Ok, result);
            Ok(report)
        }
        Operation::Rotate => {
            let dir = super::history::storage_dir();
            let path = dir.join("network-module.sqlite3");
            let _lease = input::claim(&dir.join("device-input"), serial)
                .map_err(|_| "Телефон занят. Завершите текущую операцию.")?;
            let url = rotation_url(&path, serial)?;
            let profile = network_profile::load(&path, serial)?;
            let unchanged = || {
                check()?;
                if rotation_url(&path, serial)? != url
                    || network_profile::load(&path, serial)? != profile
                {
                    return Err("Привязка телефона изменилась во время ротации.");
                }
                Ok(())
            };
            rotate(
                || {
                    unchanged()?;
                    let report = inspect()?;
                    unchanged()?;
                    Ok(report)
                },
                || {
                    unchanged()?;
                    let response = hub_client::agent()
                        .get(url.as_str())
                        .header("User-Agent", "DroidHub-Rotate/1.0")
                        .call()
                        .map_err(|_| {
                            "Не удалось выполнить запрос ротации. Проверьте IP перед повтором."
                        })?;
                    if !response.status().is_success() {
                        return Err("Сервер не подтвердил запрос ротации.");
                    }
                    Ok(())
                },
                || thread::sleep(Duration::from_secs(1)),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn report(last: u8) -> Report {
        Report {
            confirmed_ip: Some([192, 0, 2, last].into()),
            ..Report::default()
        }
    }

    #[test]
    fn one_request_and_bounded_confirmation() {
        let mut observations = [1, 1, 1, 2].into_iter();
        let mut requests = 0;
        let result = rotate(
            || Ok(report(observations.next().unwrap())),
            || {
                requests += 1;
                Ok(())
            },
            || {},
        )
        .unwrap();
        assert_eq!(requests, 1);
        assert_eq!(result.confirmed_ip, report(2).confirmed_ip);
        assert!(rotate(|| Ok(report(1)), || Ok(()), || {}).is_err());
    }

    #[test]
    fn rejects_missing_baseline_and_changed_transport() {
        assert!(rotate(|| Ok(Report::default()), || panic!(), || {}).is_err());
        let mut data = [Ok(report(1)), Err("USB_SESSION_CHANGED")].into_iter();
        assert_eq!(
            rotate(|| data.next().unwrap(), || Ok(()), || {}),
            Err("USB_SESSION_CHANGED")
        );
    }

    #[test]
    fn reads_only_selected_url_and_never_echoes_bad_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("network");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE phone_bindings(serial,rotation_url);
            INSERT INTO phone_bindings VALUES('a','https://example.org/change?id=1'),('b','file:///secret'),('c','https://secret@host/');").unwrap();
        assert_eq!(
            rotation_url(&path, "a").unwrap().as_str(),
            "https://example.org/change?id=1"
        );
        for serial in ["b", "c", "missing"] {
            assert!(!rotation_url(&path, serial).unwrap_err().contains("secret"));
        }
    }
}

fn vless_uri(path: &Path, serial: &str) -> Result<Zeroizing<String>> {
    const MISSING: &str = "Укажите персональную ссылку VLESS или шаблон каскада.";
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| network_profile::DB)?;
    let tx = db
        .unchecked_transaction()
        .map_err(|_| network_profile::DB)?;
    let (personal, slot, cascade) = tx.query_row(
        "SELECT vless_uri,slot_name,cascade_id FROM phone_bindings WHERE serial=? AND mode='vless_cascade'",
        [serial],|r| Ok((Zeroizing::new(r.get::<_,String>(0)?),r.get::<_,String>(1)?,r.get::<_,String>(2)?))
    ).map_err(|_| MISSING)?;
    if !personal.trim().is_empty() {
        return Ok(Zeroizing::new(personal.trim().into()));
    }
    let slot = if slot.is_empty() { serial } else { &slot };
    let mut statement = tx
        .prepare(
            "SELECT vless_template,entry_host,entry_port,exit_host,exit_port FROM cascade_profiles
         WHERE (?1='' AND is_active=1) OR (?1<>'' AND id=?1) LIMIT 2",
        )
        .map_err(|_| MISSING)?;
    let mut rows = statement.query([cascade]).map_err(|_| MISSING)?;
    let r = rows.next().map_err(|_| MISSING)?.ok_or(MISSING)?;
    let template = Zeroizing::new(r.get::<_, String>(0).map_err(|_| MISSING)?);
    let text = |index: usize| r.get::<_, String>(index).map_err(|_| MISSING);
    let port = |index: usize| {
        r.get::<_, i64>(index)
            .map(|p| p.to_string())
            .map_err(|_| MISSING)
    };
    let uri = Zeroizing::new(
        template
            .trim()
            .replace("{slot}", slot)
            .replace("{serial}", serial)
            .replace("{entry_host}", &text(1)?)
            .replace("{entry_port}", &port(2)?)
            .replace("{exit_host}", &text(3)?)
            .replace("{exit_port}", &port(4)?),
    );
    if uri.is_empty() || rows.next().map_err(|_| MISSING)?.is_some() {
        return Err(MISSING);
    }
    Ok(uri)
}

#[test]
fn personal_vless_precedes_template_and_ambiguous_defaults_fail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("net");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE phone_bindings(serial,mode,vless_uri,slot_name,cascade_id);
        INSERT INTO phone_bindings VALUES('s','vless_cascade','vless://one@host:1','','');
        CREATE TABLE cascade_profiles(id,is_active,vless_template,entry_host,entry_port,exit_host,exit_port);
        INSERT INTO cascade_profiles VALUES('a',1,'vless://{slot}@{entry_host}:{entry_port}#{serial}-{exit_host}-{exit_port}','in',443,'out',80);").unwrap();
    assert_eq!(
        vless_uri(&path, "s").unwrap().as_str(),
        "vless://one@host:1"
    );
    db.execute("UPDATE phone_bindings SET vless_uri=''", [])
        .unwrap();
    assert_eq!(
        vless_uri(&path, "s").unwrap().as_str(),
        "vless://s@in:443#s-out-80"
    );
    db.execute(
        "INSERT INTO cascade_profiles SELECT * FROM cascade_profiles",
        [],
    )
    .unwrap();
    assert!(vless_uri(&path, "s").is_err());
}
